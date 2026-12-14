# frozen_string_literal: true
require_relative "native"
require "optparse"
options = {}
OptionParser
  .new do |parser|
    parser.on("--prepared PATH") { |value| options[:prepared] = value }
    parser.on("--runtime PATH") { |value| options[:runtime] = value }
    parser.on("--index-sqlite-lib PATH") { |value| ENV["DISCORD_MIGRATION_SQLITE_LIB"] = value }
    parser.on("--sqlite-lib PATH") { |value| options[:sqlite_lib] = value }
    parser.on("--apply") { options[:apply] = true }
    parser.on("--verify") { options[:verify] = true }
    parser.on("--audit-audience") { options[:audience] = true }
  end
  .parse!
raise "--prepared and --runtime are required" unless options[:prepared] && options[:runtime]
raise "choose one operation" if options.values_at(:apply, :verify, :audience).count(true) > 1
DiscordMigration::NativeRuntime.load!(options[:runtime], sqlite_lib: options[:sqlite_lib])
bundle = DiscordMigration::NativeBundle.new(options[:prepared])
output = $stdout
begin
  $stdout = $stderr
  importer = DiscordMigration::NativeImporter.new(bundle)
  result =
    if options[:apply]
      importer.execute
    elsif options[:verify] || options[:audience]
      importer.verify(approved_audience: !!options[:audience])
    else
      importer.preflight
    end
  DiscordMigration::JsonStream.write(result, output)
  output.write("\n")
ensure
  $stdout = output
  importer&.close
  bundle.close
end
