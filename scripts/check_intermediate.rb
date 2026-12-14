# frozen_string_literal: true
# Reads a converted artifact with the pinned native library; never boots Rails.
require "json"
require "digest"
require "set"
require "pathname"
gem_root, core, importer, artifact, bundle_gems = ARGV
if gem_root && !gem_root.empty?
  Gem.use_paths(Gem.dir, Gem.path + [gem_root] + bundle_gems.to_s.split(File::PATH_SEPARATOR))
end
require File.join(core, "lib", "migrations")
%w[tag_link_path name_resolver placeholder_linkages placeholder_resolver].each do |file|
  require File.join(importer, "#{file}.rb")
end
manifest = JSON.parse(File.read(File.join(artifact, "manifest.json")))
manifest
  .fetch("files")
  .each do |name, expected|
    unless Digest::SHA256.file(File.join(artifact, name)).hexdigest == expected
      raise "artifact changed: #{name}"
    end
  end
path = File.join(artifact, "intermediate.db")
# The actual native migrator must recognize our ledger and leave the schema intact.
Migrations::Database.migrate(path, migrations_path: File.join(core, "db", "intermediate_db_schema"))
db = Migrations::Database.connect(path)
begin
  manifest
    .fetch("counts")
    .each do |table, expected|
      unless db.query_value("SELECT count(*) FROM #{table}") == expected
        raise "count mismatch: #{table}"
      end
    end
  unless db.query_value("SELECT count(*) FROM posts WHERE typeof(original_id) != 'text'") == 0
    raise "source ID coerced"
  end
  class FixtureMaps
    def initialize(db)
      @posts =
        db
          .query("SELECT original_id, topic_id, post_number FROM posts")
          .to_h { |row| [row[:original_id], { topic_id: 101, post_number: row[:post_number] }] }
      @users =
        db
          .query("SELECT original_id, username FROM users")
          .to_h do |row|
            [row[:original_id], { username: "resolved_#{row[:username]}", name: row[:username] }]
          end
      @uploads =
        db
          .query("SELECT id FROM upload_sources")
          .to_h { |row| [row[:id], "[resolved upload](upload://synthetic.txt)"] }
    end
    def post(id) = @posts[id]
    def user(id) = @users[id]
    def upload_markdown(id) = @uploads[id]
    def base_url = "https://migration.invalid"
  end
  resolver = Migrations::Importer::PlaceholderResolver.new(db, FixtureMaps.new(db), owner_type: 1)
  items = db.query("SELECT original_id AS id, raw FROM posts")
  resolved = resolver.resolve_all(items)
  raise "orphan native placeholder" unless resolver.orphan_placeholders.empty?
  raise "unresolved native embed" unless resolver.unresolved_embeds.empty?
  if resolved.values.any? { |body| Migrations::Placeholder.include?(body) }
    raise "placeholder remains"
  end
  {
    "embed_links" => "https://migration.invalid/t/",
    "embed_mentions" => "@resolved_",
    "embed_uploads" => "upload://synthetic.txt",
  }.each do |table, expected|
    if db.query_value("SELECT count(*) FROM #{table}") > 0 &&
         resolved.values.none? { |body| body.include?(expected) }
      raise "native #{table} resolution did not render"
    end
  end
  puts JSON.pretty_generate(
         {
           native_reader: true,
           native_placeholders: true,
           rails_import: false,
           counts: manifest.fetch("counts"),
         },
       )
ensure
  db.close
end
