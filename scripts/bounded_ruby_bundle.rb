# frozen_string_literal: true
require "rubygems"
Gem.use_paths(Gem.default_dir, [Gem.default_dir, *ENV.fetch("GEM_PATH", "").split(File::PATH_SEPARATOR).select { |path| path.start_with?("/nix/store/") }]) unless ENV["DISCORD_MIGRATION_SQLITE_LIB"]
require_relative "../importer/bundle"
bundle = DiscordMigration::Bundle.new(ARGV.fetch(0))
begin
  File.open(File::NULL,"w") do |output|
    DiscordMigration::JsonStream.write(bundle.archive,output)
    DiscordMigration::JsonStream.write(bundle.plan,output)
  end
  puts JSON.generate(messages: bundle.archive.fetch("messages").size, topics: bundle.plan.fetch("topics").size)
ensure
  bundle.close
end
