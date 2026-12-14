# frozen_string_literal: true
require "tmpdir"
require "securerandom"
require "open3"
require "json"
require "digest"

# All mutation and cleanup is confined to a newly created scratch database.
database = "discord_migration_recovery_#{SecureRandom.hex(6)}"
created = false
def command(*args)
  out, err, status = Open3.capture3(*args)
  raise "#{args.first} failed: #{err}" unless status.success?
  out
end
Dir.mktmpdir("discord-recovery-") do |dir|
  baseline = "#{dir}/baseline.dump"
  source = "#{dir}/source.dump"
  begin
    command("pg_dump", "--no-owner", "--no-privileges", "-Fc", "-f", source, "discourse_test")
    command("createdb", database)
    created = true
    command(
      "pg_restore",
      "--exit-on-error",
      "--no-owner",
      "--no-privileges",
      "-d",
      database,
      source,
    )
    runner = File.join(__dir__, "recovery_runner.rb")
    env = { "RAILS_ENV" => "test", "RAILS_DB" => database, "LOAD_PLUGINS" => "1" }
    run =
      lambda do |stage|
        Open3.capture3(
          env.merge("DISCORD_MIGRATION_RECOVERY_STAGE" => stage),
          "bundle",
          "exec",
          "rails",
          "runner",
          runner,
        )
      end
    out, err, status = run.call("prepare")
    raise "scratch setup failed: #{err}" unless status.success?
    expected = JSON.parse(out)
    command("pg_dump", "--no-owner", "--no-privileges", "-Fc", "-f", baseline, database)
    evidence = { baseline_sha256: Digest::SHA256.file(baseline).hexdigest, stages: [] }
    %w[category post].each do |stage|
      _, err, status = run.call(stage)
      unless status.signaled? && status.termsig == 9
        raise "expected actual process interruption at #{stage}: #{err}"
      end
      out, err, status = run.call("resume")
      raise "resume failed at #{stage}: #{err}" unless status.success?
      resumed = JSON.parse(out)
      command(
        "pg_restore",
        "--exit-on-error",
        "--clean",
        "--if-exists",
        "--no-owner",
        "--no-privileges",
        "-d",
        database,
        baseline,
      )
      out, err, status = run.call("prepare")
      raise "restore check failed: #{err}" unless status.success?
      restored = JSON.parse(out)
      raise "restored counts differ from backup" unless restored == expected
      evidence[:stages] << { stage: stage, resumed: resumed, restored: restored }
    end
    puts JSON.pretty_generate(evidence)
  ensure
    command("dropdb", database) if created
  end
end
