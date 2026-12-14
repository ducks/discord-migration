use discord_migration::{
    archive::Archive,
    bundle,
    plan::{Approval, Category, Identity},
    planner,
};
use std::path::Path;
#[test]
fn approved_bundle_is_portable_and_hash_bound() {
    let a = Archive::load(Path::new("fixtures/archive.json")).unwrap();
    let mut config = planner::Config::default();
    for (id, ch) in &a.channels {
        config.categories.insert(
            id.clone(),
            Category {
                target_key: id.clone(),
                name: ch.name.clone(),
                audience: ch.audience.clone(),
                target_group_ids: vec![3],
                public: false,
            },
        );
    }
    for id in a.authors.keys() {
        config.identities.insert(
            id.clone(),
            Identity::Placeholder {
                username: format!("discord_fixture_{id}"),
            },
        );
    }
    let mut p = planner::build(&a, &config).unwrap();
    for issue in &p.unresolved {
        assert!(issue.starts_with("source-access:"));
        p.acknowledgements
            .insert(issue.clone(), "synthetic fixture".into());
    }
    p.unresolved.clear();
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("bundle");
    assert!(bundle::build(&a, &p, Path::new("fixtures"), &target).is_err());
    p.approval = Some(Approval {
        plan_hash: p.digest().unwrap(),
        target_id: "http://test.localhost".into(),
        reviewer: "fixture".into(),
    });
    bundle::build(&a, &p, Path::new("fixtures"), &target).unwrap();
    assert!(bundle::build(&a, &p, Path::new("fixtures"), &target).is_err());
    assert_eq!(
        discord_migration::digest(&std::fs::read(target.join("plan.json")).unwrap()),
        p.digest().unwrap()
    );
    assert_eq!(
        discord_migration::digest(&std::fs::read(target.join("archive.json")).unwrap()),
        p.archive_hash
    );
    a.verify_objects(&target).unwrap();
    let indexed = discord_migration::disk_bundle::validate(&target).unwrap();
    assert_eq!(indexed.digest().unwrap(), p.digest().unwrap());
    let portable_plan = dir.path().join("source-plan.jsonl");
    planner::write_new(&p, &portable_plan).unwrap();
    let mut indexed = discord_migration::disk_plan::DiskPlan::read_jsonl(
        discord_migration::disk_archive::DiskArchive::open(Path::new("fixtures/archive.json"))
            .unwrap(),
        &portable_plan,
    )
    .unwrap();
    let disk_target = dir.path().join("disk-bundle");
    discord_migration::disk_bundle::build(&mut indexed, Path::new("fixtures"), &disk_target)
        .unwrap();
    for name in ["archive.json", "plan.json", "approval.json"] {
        assert_eq!(
            std::fs::read(target.join(name)).unwrap(),
            std::fs::read(disk_target.join(name)).unwrap()
        );
    }
    assert!(discord_migration::disk_bundle::build(
        &mut indexed,
        Path::new("fixtures"),
        &disk_target
    )
    .is_err());
    use std::io::Write;
    std::fs::OpenOptions::new()
        .append(true)
        .open(disk_target.join("plan.json"))
        .unwrap()
        .write_all(b" ")
        .unwrap();
    assert!(discord_migration::disk_bundle::validate(&disk_target).is_err());

    let status = std::process::Command::new("ruby")
        .args([
            "-Iimporter",
            "--disable-gems",
            "-e",
            r#"
      require "rubygems"
      Gem.use_paths(Gem.default_dir, [Gem.default_dir, *ENV.fetch("GEM_PATH", "").split(File::PATH_SEPARATOR).select { |path| path.start_with?("/nix/store/") }])
      require "bundle"
      b=DiscordMigration::Bundle.new(ARGV.fetch(0))
      raise 'wrong message count' unless b.archive.fetch('messages').size == 4
      File.write(File.join(ARGV.fetch(0),'plan.json'), '{}')
      begin
        DiscordMigration::Bundle.new(ARGV.fetch(0))
        raise 'accepted corrupt plan'
      rescue RuntimeError => e
        raise unless e.message == 'plan approval hash mismatch'
      end
    "#,
        ])
        .arg(&target)
        .status()
        .unwrap();
    assert!(status.success());

    if let Ok(destination) = std::env::var("DISCORD_MIGRATION_FIXTURE_BUNDLE") {
        bundle::build(&a, &p, Path::new("fixtures"), Path::new(&destination)).unwrap();
        let mut text_archive = a.clone();
        text_archive.attachments.clear();
        for message in text_archive.messages.values_mut() {
            message.attachment_ids.clear();
        }
        let mut text_plan = p.clone();
        text_plan.archive_hash = discord_migration::hash(&text_archive).unwrap();
        text_plan.approval.as_mut().unwrap().plan_hash = text_plan.digest().unwrap();
        bundle::build(
            &text_archive,
            &text_plan,
            Path::new("fixtures"),
            Path::new(&format!("{destination}-text")),
        )
        .unwrap();
    }
}
