# frozen_string_literal: true
# Called only in a newly-created scratch database by bounded_target_benchmark.py.
require_relative "chat"
database = ActiveRecord::Base.connection_db_config.database
raise "scaling requires a scratch database" unless database.start_with?("discord_migration_scale_")
SiteSetting.disable_emails = "yes"
SiteSetting.chat_enabled = true
SiteSetting.enable_public_channels = true
SiteSetting.chat_channel_retention_days = 0
WebHook.where(active: true).update_all(active: false)
stage = ENV.fetch("DISCORD_SCALE_STAGE")
if stage == "seed"
  count = Integer(ENV.fetch("DISCORD_SCALE_EXISTING"))
  raise "invalid target count" unless count.positive?
  category =
    Category.create!(name: "Unrelated existing history", user_id: Discourse::SYSTEM_USER_ID)
  topic =
    Topic.create!(
      title: "Unrelated existing target history",
      user_id: Discourse::SYSTEM_USER_ID,
      category_id: category.id,
    )
  DB.exec(<<~SQL, count: count, topic: topic.id)
    WITH inserted AS (
      INSERT INTO posts(user_id,topic_id,post_number,raw,cooked,created_at,updated_at,last_version_at)
      SELECT -1,:topic,n,'Unrelated target history','<p>Unrelated target history</p>',now(),now(),now()
      FROM generate_series(1,:count) n RETURNING id
    )
    INSERT INTO post_custom_fields(post_id,name,value,created_at,updated_at)
    SELECT id,'import_id','bounded-unrelated:' || id,now(),now() FROM inserted
  SQL
  puts JSON.generate(existing_posts: count)
else
  output = $stdout
  begin
    $stdout = $stderr
    started = Process.clock_gettime(Process::CLOCK_MONOTONIC)
    bundle = DiscordMigration::Bundle.new(ENV.fetch("DISCORD_SCALE_BUNDLE"))
    bundle.approval["target_id"] = Discourse.base_url
    adapter =
      (
        if bundle.plan.fetch("destination", "topics") == "chat"
          DiscordMigration::ChatImporter
        else
          DiscordMigration::Importer
        end
      )
    importer = adapter.new(bundle)
    before = [
      User.count,
      Category.count,
      Topic.count,
      Post.count,
      Chat::Channel.count,
      Chat::Message.count,
    ]
    report = stage == "verify" ? importer.verify : importer.execute
    File.open(ENV.fetch("DISCORD_SCALE_REPORT"), "w") do |file|
      DiscordMigration::JsonStream.write(report, file)
    end
    after = [
      User.count,
      Category.count,
      Topic.count,
      Post.count,
      Chat::Channel.count,
      Chat::Message.count,
    ]
    raise "retry or verification wrote records" if stage != "apply" && before != after
    result = {
      stage: stage,
      destination: importer.destination,
      counts: after,
      source_messages: bundle.archive.fetch("messages").size,
      source_channels: bundle.archive.fetch("channels").size,
      source_authors: bundle.archive.fetch("authors").size,
      elapsed_seconds: Process.clock_gettime(Process::CLOCK_MONOTONIC) - started,
      peak_rss_kib: File.read("/proc/self/status")[/VmHWM:\s+(\d+)/, 1].to_i,
    }
  ensure
    $stdout = output
    importer&.close
    bundle&.close
  end
  puts JSON.generate(result)
end
