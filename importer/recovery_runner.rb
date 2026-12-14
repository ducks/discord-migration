# frozen_string_literal: true
# Only called by the disposable database recovery drill.
require_relative "discourse"
database = ActiveRecord::Base.connection_db_config.database
unless database.start_with?("discord_migration_recovery_")
  raise "recovery runner requires its own scratch database"
end
SiteSetting.disable_emails = "yes"
output = $stdout
begin
  $stdout = $stderr
  bundle = DiscordMigration::Bundle.new(ENV.fetch("DISCORD_MIGRATION_TEST_BUNDLE") + "-text")
  bundle.approval["target_id"] = Discourse.base_url
  importer = DiscordMigration::Importer.new(bundle)
  stage = ENV.fetch("DISCORD_MIGRATION_RECOVERY_STAGE")
  unless stage == "prepare"
    if %w[category post].include?(stage)
      checkpoint = importer.method(:checkpoint)
      importer.define_singleton_method(:checkpoint) do |kind, id, target|
        Process.kill("KILL", Process.pid) if kind == stage
        checkpoint.call(kind, id, target)
      end
    end
    importer.execute
    importer.verify
  end
  counts = {
    users: User.count,
    categories: Category.count,
    posts: Post.count,
    markers: PluginStoreRow.count,
  }
ensure
  $stdout = output
end
output.puts JSON.generate(counts)
