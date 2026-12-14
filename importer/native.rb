# frozen_string_literal: true
require_relative "discourse"
require "tmpdir"
require "fileutils"
require "set"

module DiscordMigration
  module NativeRuntime
    REVISION = "96ce8d44401a8a568ecc71561c26dca8ec6bfeb8"

    def self.load!(path, sqlite_lib: nil)
      manifest = JsonReader.small(File.join(path, "runtime.json"))
      raise "unsupported native runtime" unless manifest.fetch("revision") == REVISION
      manifest
        .fetch("files")
        .each do |relative, digest|
          file = File.realpath(File.join(path, relative))
          raise "native runtime path escape" unless file.start_with?(File.realpath(path) + "/")
          raise "native runtime changed" unless Digest::SHA256.file(file).hexdigest == digest
        end
      $LOAD_PATH.unshift(sqlite_lib) if sqlite_lib
      require File.join(path, "core/lib/migrations")
      %w[tag_link_path name_resolver placeholder_linkages placeholder_resolver].each do |name|
        require File.join(path, "importer", "#{name}.rb")
      end
    end
  end

  class NativeBundle < Bundle
    attr_reader :db, :native_manifest

    def initialize(prepared)
      prepared = File.realpath(prepared)
      verification = RecordIndex.new
      receipt =
        verification.mapped_document(
          File.join(prepared, "receipt.json"),
          "receipt",
          %w[version plan_hash archive_hash schema_revision files],
          %w[files],
        )
      unless receipt.fetch("version") == 1 &&
               receipt.fetch("schema_revision") == NativeRuntime::REVISION
        raise "unsupported native receipt"
      end
      count = 0
      RecordIndex.each_file(prepared) do |path|
        next if path == File.join(prepared, "receipt.json")
        relative = path.delete_prefix(prepared + "/")
        raise "prepared file coverage changed" unless receipt.fetch("files").key?(relative)
        count += 1
      end
      raise "prepared file coverage changed" unless count == receipt.fetch("files").size
      receipt
        .fetch("files")
        .each do |relative, digest|
          file = File.realpath(File.join(prepared, relative))
          raise "prepared path escape" unless file.start_with?(prepared + "/")
          unless Digest::SHA256.file(file).hexdigest == digest
            raise "prepared input changed: #{relative}"
          end
        end
      super(File.join(prepared, "bundle"))
      unless receipt.fetch("plan_hash") == hash &&
               receipt.fetch("archive_hash") == plan.fetch("archive_hash")
        raise "prepared approval changed"
      end
      @native_manifest =
        index.mapped_document(
          File.join(prepared, "native/manifest.json"),
          "native",
          %w[
            format_version
            discourse_schema_revision
            archive_hash
            approval
            counts
            category_policy
            approved_categories
            source_channels
            source_attachments
            identities
            exclusions
            accepted_losses
            source_cutoff
            import_status
            files
          ],
          %w[
            approved_categories
            source_channels
            source_attachments
            identities
            exclusions
            accepted_losses
          ],
        )
      raise "native approval mismatch" unless native_manifest.fetch("approval") == approval
      @scratch = Dir.mktmpdir("discord-native-read-")
      FileUtils.cp(
        File.join(prepared, "native/intermediate.db"),
        File.join(@scratch, "intermediate.db"),
      )
      @db =
        Extralite::Database.new(
          File.join(@scratch, "intermediate.db"),
          readonly: true,
          stmt_cache: false,
        )
      SqliteBudget.pragmas.each { |sql| @db.query(sql) }
      @prefix =
        "discord:#{archive.fetch("manifest").fetch("guild_id")}:#{plan.fetch("archive_hash")[0, 16]}"
    rescue Exception
      close
      raise
    ensure
      verification&.close
    end

    def namespace = super + ":native"
    def native_id(kind, id) = "#{@prefix}:#{kind}:#{id}"
    def source_id(kind, id)
      prefix = "#{@prefix}:#{kind}:"
      id.delete_prefix(prefix) if id.is_a?(String) && id.start_with?(prefix)
    end

    class Rows < IndexedArray
      def initialize(bundle, id)
        @bundle, @id = bundle, id
      end
      def size = @bundle.plan.fetch("message_chunks", {}).fetch(@id, [nil]).size
      def fetch(position)
        position += size if position.negative?
        raise IndexError, position.to_s unless position >= 0 && position < size
        key = @bundle.native_id("post", position.zero? ? @id : "#{@id}:part:#{position + 1}")
        @bundle.db.query("SELECT original_id,raw FROM posts WHERE original_id=?", key).first ||
          raise("native post missing")
      end
      def each
        return enum_for(:each) unless block_given?
        size.times { |position| yield fetch(position) }
      end
    end

    class Bodies < IndexedArray
      def initialize(rows) = @rows = rows
      def size = @rows.size
      def fetch(position) = @rows.fetch(position).fetch(:raw)
      def each
        return enum_for(:each) unless block_given?
        @rows.each { |row| yield row.fetch(:raw) }
      end
    end
    def rows_for(id) = Rows.new(self, id)

    def media(id)
      key = native_id("upload", id)
      size =
        db
          .query("SELECT length(data) AS size FROM upload_sources WHERE id = ?", key)
          .first
          &.fetch(:size)
      raise "native media missing" unless size
      Tempfile.create("discord-native-media-") do |file|
        file.binmode
        offset = 0
        while offset < size
          chunk =
            db
              .query(
                "SELECT substr(data, ?, 65536) AS data FROM upload_sources WHERE id = ?",
                offset + 1,
                key,
              )
              .first
              .fetch(:data)
          raise "native media truncated" if chunk.nil? || chunk.empty?
          file.write(chunk)
          offset += chunk.bytesize
        end
        file.flush
        expected = archive.fetch("attachments").fetch(id).fetch("status")
        unless Digest::SHA256.file(file.path).hexdigest == expected.fetch("sha256") &&
                 size == expected.fetch("bytes")
          raise "native media hash mismatch"
        end
        yield file.path
      end
    end

    def close
      @db&.close
      @db = nil
      FileUtils.remove_entry(@scratch) if @scratch && File.directory?(@scratch)
      @scratch = nil
      super
    end
  end

  class NativeImporter < Importer
    class Maps
      def initialize(importer)
        @importer = importer
      end
      def base_url = Discourse.base_url
      def user(id) = @importer.native_user(id)&.then { |u| { username: u.username, name: u.name } }
      def post(id) =
        @importer.native_post(id)&.then { |p| { topic_id: p.topic_id, post_number: p.post_number } }
      def upload_markdown(id)
        source = @importer.bundle.source_id("upload", id)
        return unless source
        target = PluginStore.get(@importer.bundle.namespace, "upload:#{source}")
        upload = Upload.find_by(id: target)
        if upload
          UploadMarkdown.new(upload).to_markdown(
            display_name:
              @importer.bundle.archive.fetch("attachments").fetch(source).fetch("filename"),
          )
        end
      end
    end

    def chunks_for(id) = NativeBundle::Bodies.new(bundle.rows_for(id))

    def native_user(id) = @users[bundle.source_id("user", id)]
    def native_post(id) = @part_posts[bundle.source_id("post", id)]

    def attachment_markdown(source)
      source
        .fetch("attachment_ids")
        .each do |id|
          attachment = bundle.archive.fetch("attachments").fetch(id)
          next unless attachment.fetch("status").fetch("state") == "downloaded"
          target = PluginStore.get(bundle.namespace, "upload:#{id}")
          next if target && Upload.exists?(target)
          upload = nil
          bundle.media(id) do |path|
            upload =
              create_upload(
                @users.fetch(source.fetch("author_id")).id,
                path,
                attachment.fetch("filename"),
              )
          end
          raise "native upload failed" unless upload&.persisted?
          PluginStore.set(
            bundle.namespace,
            "upload-evidence:#{id}",
            binary_evidence(upload, attachment),
          )
          checkpoint("upload", id, upload.id)
        end
      ""
    end

    def rendered_part(post)
      source_id = post.custom_fields.fetch("discord_source_id")
      index = post.custom_fields.fetch("discord_part_index", "0").to_i
      row = bundle.rows_for(source_id).fetch(index)
      resolver =
        Migrations::Importer::PlaceholderResolver.new(bundle.db, Maps.new(self), owner_type: 1)
      raw =
        resolver.resolve_all([{ id: row.fetch(:original_id), raw: row.fetch(:raw) }]).fetch(
          row.fetch(:original_id),
        )
      unless resolver.unresolved_embeds.empty? && resolver.orphan_placeholders.empty?
        raise "native placeholders unresolved"
      end
      source = bundle.archive.fetch("messages").fetch(source_id)
      source = source.merge("reply_to" => nil) unless index.zero?
      [raw, ["native_intermediate"], source]
    end
  end
end
