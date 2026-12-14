# frozen_string_literal: true
require_relative "chat"
require "optparse"
options = {}
OptionParser
  .new do |parser|
    parser.on("--destination DESTINATION", %w[topics chat]) do |value|
      options[:destination] = value
    end
    parser.on("--sqlite-lib PATH") { |value| ENV["DISCORD_MIGRATION_SQLITE_LIB"] = value }
    parser.on("--bundle PATH") { |value| options[:bundle] = value }
    parser.on("--audit-audience") { options[:audience] = true }
    parser.on("--verify") { options[:verify] = true }
    parser.on("--apply") { options[:apply] = true }
  end
  .parse!
raise "--bundle is required" unless options[:bundle]
if options.values_at(:apply, :verify, :audience).count(true) > 1
  raise "choose only one of --apply, --verify or --audit-audience"
end
output = $stdout
begin
  $stdout = $stderr
  bundle = DiscordMigration::Bundle.new(options[:bundle])
  destination = bundle.plan.fetch("destination", "topics")
  if options[:destination] && options[:destination] != destination
    raise "destination differs from reviewed plan"
  end
  adapter = destination == "chat" ? DiscordMigration::ChatImporter : DiscordMigration::Importer
  importer = adapter.new(bundle)
  result =
    (
      if options[:audience]
        importer.verify(approved_audience: true)
      else
        (
          if options[:verify]
            importer.verify
          else
            (options[:apply] ? importer.execute : importer.preflight)
          end
        )
      end
    )
  DiscordMigration::JsonStream.write(result, output)
  output.write("\n")
ensure
  $stdout = output
  importer&.close
  bundle&.close
end
