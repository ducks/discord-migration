# frozen_string_literal: true
require "rails_helper"
require "timeout"
require "tmpdir"
require "fileutils"
require_relative "discourse"

RSpec.describe DiscordMigration::Importer do
  let(:fixture) do
    ENV.fetch("DISCORD_MIGRATION_TEST_BUNDLE", "/tmp/discord-migration-bundle") + "-text"
  end
  let(:bundle) { DiscordMigration::Bundle.new(fixture) }
  let(:importer) { described_class.new(bundle) }

  before do
    SiteSetting.disable_emails = "yes"
    SiteSetting.authorized_extensions = "txt"
    bundle.approval["target_id"] = Discourse.base_url
  end

  it "imports dates, ownership and staff-only categories without notifications, then resumes" do
    before_counts = [
      Notification.count,
      UserHistory.where(action: UserHistory.actions[:send_password_reset]).count,
      WebHookEvent.count,
    ]
    report = importer.execute
    expect(report[:posts].size).to eq(4)
    expect(report[:users].size).to eq(2)
    expect(report[:categories].size).to eq(2)
    expect(
      [
        Notification.count,
        UserHistory.where(action: UserHistory.actions[:send_password_reset]).count,
        WebHookEvent.count,
      ],
    ).to eq(before_counts)
    report[:users].each_value do |id|
      user = User.find(id)
      expect(user.active).to eq(false)
      expect(user.staged).to eq(true)
      expect(user.suspended?).to eq(true)
      expect(user.email).to end_with("@discord.invalid")
      expect(user.email_tokens).to be_empty
    end
    outsider = Fabricate(:user)
    requested = bundle.plan.fetch("categories").values.map { |m| m.fetch("name") }
    report[:categories].each_value do |id|
      expect(requested).to include(Category.find(id).name)
      expect(Guardian.new(outsider).can_see?(Category.find(id))).to eq(false)
      expect(Guardian.new(nil).can_see?(Category.find(id))).to eq(false)
    end
    posts = report[:posts].values.map { |id| Post.find(id) }
    expect(posts.map(&:topic_id).uniq.size).to eq(2)
    report[:posts].each do |source_id, target_id|
      source = bundle.archive.fetch("messages").fetch(source_id)
      expect(Post.find(target_id).user_id).to eq(report[:users].fetch(source.fetch("author_id")))
    end
    expect(posts.map(&:created_at).uniq).to eq([Time.iso8601("2026-11-05T10:00:00Z")])
    expect(posts.last.uploads).to be_empty
    counts = [User.count, Category.count, Topic.count, Post.count, Upload.count]
    repeated = described_class.new(bundle).execute
    expect(repeated[:posts]).to eq(report[:posts])
    expect(described_class.new(bundle).verify[:posts]).to eq(report[:posts])
    expect(described_class.new(bundle).verify(approved_audience: true)[:audience_mode]).to eq(
      "approved",
    )
    expect([User.count, Category.count, Topic.count, Post.count, Upload.count]).to eq(counts)
  end

  it "refuses a different target, changed bundle, outbound hooks and changed target posts" do
    bundle.approval["target_id"] = "https://wrong.example"
    expect { importer.preflight }.to raise_error(/another target/)
    bundle.approval["target_id"] = Discourse.base_url
    SiteSetting.disable_emails = "no"
    expect { importer.preflight }.to raise_error(/outbound email/)
    SiteSetting.disable_emails = "yes"
    report = importer.execute
    post = Post.find(report[:posts].values.first)
    post.update_column(:raw, "Operator changed this")
    expect { described_class.new(bundle).execute }.to raise_error(/target post was changed/)
    PluginStore.set(bundle.namespace, "bundle", { hash: "different" })
    expect { importer.preflight }.to raise_error(/reviewed delta/)
  end

  it "rolls back a failed post checkpoint and resumes without duplicate posts" do
    original = importer.method(:checkpoint)
    failed = false
    importer.define_singleton_method(:checkpoint) do |kind, id, target|
      if kind == "post" && !failed
        failed = true
        raise "simulated interruption"
      end
      original.call(kind, id, target)
    end
    expect { importer.execute }.to raise_error(/simulated interruption/)
    expect(
      PostCustomField.where(name: "import_id").where("value LIKE ?", "#{bundle.namespace}:post:%"),
    ).to be_empty
    report = described_class.new(bundle).execute
    expect(report[:posts].size).to eq(4)
    expect(
      PostCustomField
        .where(name: "import_id")
        .where("value LIKE ?", "#{bundle.namespace}:post:%")
        .count,
    ).to eq(4)
  end

  it "blocks private attachment staging on a public local file store" do
    media_bundle =
      DiscordMigration::Bundle.new(
        ENV.fetch("DISCORD_MIGRATION_TEST_BUNDLE", "/tmp/discord-migration-bundle"),
      )
    media_bundle.approval["target_id"] = Discourse.base_url
    expect { described_class.new(media_bundle).preflight }.to raise_error(/secure external uploads/)
  end

  it "validates all rendered bodies before writing and can retry a rejected render" do
    importer.preflight
    importer.import_users
    importer.import_categories
    importer.import_posts
    references = importer.instance_variable_get(:@part_posts).values
    first = Post.find(references.first.id)
    last = Post.find(references.last.id)
    original_last = last.custom_fields.fetch("discord_import_base_raw")
    first.custom_fields["discord_import_base_raw"] = "Updated first body"
    first.save_custom_fields
    last.custom_fields["discord_import_base_raw"] = "x" * (SiteSetting.max_post_length + 1)
    last.save_custom_fields
    before = Post.where(id: references.map(&:id)).order(:id).pluck(:id, :raw, :cooked)
    expect { importer.finalize_fidelity }.to raise_error(/fidelity rendering exceeds/)
    expect(Post.where(id: references.map(&:id)).order(:id).pluck(:id, :raw, :cooked)).to eq(before)
    last.custom_fields["discord_import_base_raw"] = original_last
    last.save_custom_fields
    importer.finalize_fidelity
    expect(first.reload.raw).to start_with("Updated first body")
    expect(importer.reconcile[:posts].size).to eq(4)
  end

  it "tags topics holding uncertain groupings once, without blocking import" do
    topics = bundle.plan.fetch("topics").to_a
    uncertain = topics.first.fetch("message_ids").first
    bundle.plan.fetch("assignment_reasons")[uncertain] = "uncertain: low score or ambiguous decision"
    report = importer.execute
    topic_of = ->(t) { Post.find(report[:posts].fetch(t.fetch("message_ids").first)).topic }
    tagged = topic_of.(topics.first)
    expect(tagged.tags.pluck(:name)).to eq([described_class::REVIEW_TAG])
    topics.drop(1).each { |t| expect(topic_of.(t).tags).to be_empty }

    # Staff fixing the topic and removing the tag is not undone by a rerun.
    tagged.tags = []
    described_class.new(DiscordMigration::Bundle.new(fixture)).tap do |again|
      again.bundle.approval["target_id"] = Discourse.base_url
      again.bundle.plan.fetch("assignment_reasons")[uncertain] = "uncertain: rerun"
      again.execute
    end
    expect(tagged.reload.tags).to be_empty

    SiteSetting.tagging_enabled = false
    expect { importer.preflight }.to raise_error(/enable tagging/)
  end

  it "blocks enabled outbound webhooks before writes" do
    Fabricate(:web_hook, active: true)
    expect { importer.preflight }.to raise_error(/active webhooks/)
  end

  it "keeps dry runs read-only" do
    counts = [User.count, Category.count, Post.count, PluginStoreRow.count]
    expect(importer.preflight[:writes]).to eq(false)
    expect([User.count, Category.count, Post.count, PluginStoreRow.count]).to eq(counts)
  end
  it "rejects a second database session holding the same lineage lock" do
    key = Digest::SHA256.hexdigest(bundle.namespace)[0, 15].to_i(16)
    connection = PG.connect(dbname: ActiveRecord::Base.connection_db_config.database)
    begin
      expect(connection.exec_params("SELECT pg_try_advisory_lock($1)", [key]).getvalue(0, 0)).to eq(
        "t",
      )
      expect { importer.execute }.to raise_error(/another importer/)
    ensure
      connection.exec_params("SELECT pg_advisory_unlock($1)", [key])
      connection.close
    end
    expect(importer.execute[:posts].size).to eq(4)
  end

  it "writes a parseable JSON report while importer progress goes to stderr" do
    require "stringio"
    Dir.mktmpdir("report-bundle-") do |root|
      FileUtils.cp_r("#{fixture}/.", root)
      approval = JSON.parse(File.read("#{root}/approval.json"))
      approval["target_id"] = Discourse.base_url
      File.write("#{root}/approval.json", JSON.generate(approval))
      previous_args = ARGV.dup
      previous_stdout = $stdout
      capture = StringIO.new
      begin
        ARGV.replace(["--bundle", root])
        $stdout = capture
        load File.join(__dir__, "run.rb")
      ensure
        ARGV.replace(previous_args)
        $stdout = previous_stdout
      end
      expect(JSON.parse(capture.string).fetch("writes")).to eq(false)
    end
  end

  it "detects target audience widening without changing permissions" do
    report = importer.execute
    category = Category.find(report[:categories].values.first)
    category.set_permissions("everyone" => CategoryGroup.permission_types[:readonly])
    category.save!
    expect { described_class.new(bundle).verify(approved_audience: true) }.to raise_error(
      /approved restricted audience/,
    )
    expect(category.reload.read_restricted).to eq(false)
  end
end
