# frozen_string_literal: true
require "rubygems"
Gem.use_paths(Gem.default_dir, [Gem.default_dir, *ENV.fetch("GEM_PATH", "").split(File::PATH_SEPARATOR).select { |path| path.start_with?("/nix/store/") }]) unless ENV["DISCORD_MIGRATION_SQLITE_LIB"]
require_relative "../importer/index"
if ARGV.first == "child"
  index = DiscordMigration::RecordIndex.new
  begin
    actual = %w[cache_size soft_heap_limit hard_heap_limit].map { |key| index.query("PRAGMA #{key}").first.first }
    raise "budget not applied: #{actual}" unless actual == [-4096, 33_554_432, 134_217_728]
  ensure
    index.close
  end
  exit
end
raise "defaults changed" unless DiscordMigration::SqliteBudget.settings({}) == [8, 16, 64]
["", "0", "-1", "1.5", " 4", "+4", "2097152", "9" * 30, "32"].each do |value|
  begin
    DiscordMigration::SqliteBudget.settings("DISCORD_MIGRATION_SQLITE_CACHE_MIB" => value)
  rescue StandardError
    next
  end
  raise "accepted invalid budget: #{value}"
end
environment = {
  "DISCORD_MIGRATION_SQLITE_CACHE_MIB" => "4",
  "DISCORD_MIGRATION_SQLITE_SOFT_LIMIT_MIB" => "32",
  "DISCORD_MIGRATION_SQLITE_HARD_LIMIT_MIB" => "128",
}
raise "configured budget failed" unless system(environment, RbConfig.ruby, "--disable-gems", __FILE__, "child")
