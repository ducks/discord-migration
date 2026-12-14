# frozen_string_literal: true
require "rubygems"
Gem.use_paths(Gem.default_dir, [Gem.default_dir, *ENV.fetch("GEM_PATH", "").split(File::PATH_SEPARATOR).select { |path| path.start_with?("/nix/store/") }]) unless ENV["DISCORD_MIGRATION_SQLITE_LIB"]
require_relative "../importer/index"

def assert(value, message)
  raise message unless value
end

def rejects(message)
  yield
rescue StandardError => error
  raise unless error.message.include?(message)
else
  raise "accepted invalid input: #{message}"
end

Dir.mktmpdir do |root|
  path = File.join(root,"input.json")
  index = DiscordMigration::RecordIndex.new
  begin
    # Aggregate arrays exceed the record bound, including a large single topic.
    count = 270_000
    File.open(path,"w") do |file|
      file.write('{"topics":[{"id":"t","message_ids":[')
      count.times { |i| file.write((i.zero? ? "" : ",")+JSON.generate(i.to_s)) }
      file.write(']}],"message_chunks":{"m":[')
      count.times { |i| file.write((i.zero? ? "" : ",")+'"x"') }
      file.write(']}}')
    end
    plan, digest = index.document(path,"plan")
    assert(digest == Digest::SHA256.file(path).hexdigest,"changed source byte hash")
    assert(plan.fetch("topics").first.fetch("message_ids").size == count,"lost topic members")
    assert(plan.fetch("message_chunks").fetch("m").size == count,"lost chunks")
    assert(plan.fetch("topics").first.fetch("message_ids").last == (count-1).to_s,"wrong order")
    output = File.join(root,"output.json")
    File.open(output,"w") { |file| DiscordMigration::JsonStream.write(plan,file) }
    assert(File.binread(path) == File.binread(output),"streamed JSON changed")
    rejects("stream this collection") { plan.fetch("topics").to_json }
    mapping = index.map("check")
    mapping[""] = 1
    mapping["a"] = 2
    assert(mapping.keys == ["","a"],"empty key skipped")
    assert(mapping.transform_values { |v| v+1 } == {""=>2,"a"=>3},"lazy transform changed")
    assert(index.query("PRAGMA cache_size").first.first == -8192,"unbounded cache")
    assert(index.query("PRAGMA mmap_size").first.first.zero?,"mapped database")
  ensure
    index.close
  end
  ['{"x":1,"x":2}','{"x":{"z":1,"z":2}}'].each do |invalid|
    File.write(path,invalid)
    rejects("duplicate JSON key") { DiscordMigration::JsonReader.small(path) }
  end
  File.write(path,JSON.generate({"x"=>"z"*DiscordMigration::JsonReader::MAX_RECORD}))
  rejects("record exceeds") { DiscordMigration::JsonReader.small(path) }
  [16_380,16_383,16_384].each do |padding|
    File.write(path," "*padding+'-1.25e23')
    assert(DiscordMigration::JsonReader.small(path) == -1.25e23,"number boundary changed")
  end
  value = {"unicode"=>"é🐤"*9000,"escaped"=>"\\\"\n"*9000}
  File.write(path,JSON.generate(value))
  parsed = DiscordMigration::JsonReader.small(path)
  assert(parsed == value,"unicode boundary changed")
  parsed["unicode"] = "mutable"
  assert(parsed["unicode"] == "mutable","parser leaked duplicate-key guard")
  10.times do
    temporary = DiscordMigration::RecordIndex.new
    temporary.map("check")["a"] = 1
    temporary.close
    GC.start
  end
end
puts "Ruby indexed parsing, serialization, limits and cleanup passed"
