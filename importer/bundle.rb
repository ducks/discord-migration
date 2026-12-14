# frozen_string_literal: true
require "json"
require "digest"
require "pathname"
require "time"
require_relative "index"

module DiscordMigration
  class Bundle
    attr_reader :root, :archive, :plan, :approval, :hash, :index

    def initialize(root)
      @root = File.realpath(root)
      @index = RecordIndex.new
      @plan, @hash = read_document("plan.json")
      unless %w[topics chat].include?(@plan.fetch("destination", "topics"))
        raise "unsupported destination"
      end
      @archive, archive_hash = read_document("archive.json")
      @approval = JsonReader.small(object("approval.json"))
      raise "plan approval hash mismatch" unless @hash == approval.fetch("plan_hash")
      raise "archive hash mismatch" unless archive_hash == plan.fetch("archive_hash")
      unless plan.fetch("schema_version") == 1 &&
               archive.fetch("manifest").fetch("schema_version") == 1
        raise "unsupported bundle schema"
      end
      raise "unresolved plan" unless plan.fetch("unresolved").empty?
      if approval.fetch("target_id").strip.empty? || approval.fetch("reviewer").strip.empty?
        raise "missing approval identity"
      end
      plan
        .fetch("message_chunks", {})
        .each do |id, chunks|
          content = archive.fetch("messages").fetch(id).fetch("content")
          unless content.fetch("state") == "available" && chunks.size > 1
            raise "invalid message chunks"
          end
          offset = 0
          chunks.each do |part|
            unless part.is_a?(String) && !part.empty? &&
                     content.fetch("value").byteslice(offset, part.bytesize) == part
              raise "invalid message chunks"
            end
            offset += part.bytesize
          end
          raise "invalid message chunks" unless offset == content.fetch("value").bytesize
        end
      index.query(
        "CREATE TABLE members(id TEXT PRIMARY KEY,topic TEXT NOT NULL,channel TEXT NOT NULL,seconds INTEGER NOT NULL,nanos INTEGER NOT NULL,numeric_id TEXT NOT NULL)",
      )
      index.query("CREATE INDEX members_channel ON members(channel,seconds,nanos,numeric_id)")
      accounted = index.map("accounted")
      plan
        .fetch("topics")
        .each do |topic|
          index.map("topic_ids").insert(topic.fetch("id"), true)
          topic
            .fetch("message_ids")
            .each do |id|
              accounted.insert(id, true)
              source = archive.fetch("messages").fetch(id)
              timestamp = Time.iso8601(source.fetch("created_at"))
              index.query(
                "INSERT INTO members VALUES(?,?,?,?,?,?)",
                id,
                topic.fetch("id"),
                topic.fetch("channel_id"),
                timestamp.to_i,
                timestamp.nsec,
                id.rjust(20, "0"),
              )
            end
        end
      plan
        .fetch("exclusions")
        .each_key do |id|
          accounted.insert(id, true)
          archive.fetch("messages").fetch(id)
        end
      unless accounted.size == archive.fetch("messages").size
        raise "incomplete or duplicate accounting"
      end
      plan
        .fetch("topics")
        .each do |topic|
          raise "empty topic" if topic.fetch("message_ids").empty?
          channel = archive.fetch("channels").fetch(topic.fetch("channel_id"))
          mapping = plan.fetch("categories").fetch(channel.fetch("id"))
          unless mapping.fetch("audience") == channel.fetch("audience")
            raise "source audience mismatch"
          end
          topic
            .fetch("message_ids")
            .each do |id|
              message = archive.fetch("messages").fetch(id)
              raise "cross-channel topic" unless message.fetch("channel_id") == channel.fetch("id")
              plan.fetch("identities").fetch(message.fetch("author_id"))
            end
        end
      archive
        .fetch("attachments")
        .each_value do |attachment|
          status = attachment.fetch("status")
          next unless status.fetch("state") == "downloaded"
          verify_object(status)
        end
      archive.fetch("raw_pages").each_value { |page| verify_object(page) }
    rescue Exception
      close
      raise
    end

    def close
      @index&.close
    end

    def verify_object(record)
      path = object(record.fetch("path"))
      raise "object size mismatch" unless File.size(path) == record.fetch("bytes")
      unless Digest::SHA256.file(path).hexdigest == record.fetch("sha256")
        raise "object hash mismatch"
      end
      path
    end

    def read_document(relative)
      index.document(object(relative), File.basename(relative, ".json"))
    end

    def object(relative)
      path = Pathname.new(relative)
      if path.absolute? || path.each_filename.any? { |part| part == ".." }
        raise "unsafe bundle path"
      end
      result = File.realpath(File.join(root, relative))
      unless result.start_with?(root + File::SEPARATOR) && File.file?(result)
        raise "bundle path escapes root"
      end
      result
    end

    def raw_source(source)
      page = archive.fetch("raw_pages").fetch(source.fetch("raw_page"))
      kind = "raw:#{page.fetch("sha256")}"
      messages = index.map(kind)
      unless index.map("raw_pages_read").key?(kind)
        reader = JsonReader.new(object(page.fetch("path")))
        index.query("BEGIN")
        consume = ->(_) do
          value = reader.value
          messages.insert(value.fetch("id"), value) if value.is_a?(Hash) && value.key?("id")
        end
        if reader.peek == 91
          reader.array(&consume)
        else
          seen = index.map("raw_fields:#{kind}")
          reader.object do |key|
            seen.insert(key, true)
            key == "messages" ? reader.array(&consume) : reader.value
          end
        end
        raise "raw source changed" unless reader.finish == page.fetch("sha256")
        index.map("raw_pages_read")[kind] = true
        index.query("COMMIT")
      end
      messages.fetch(source.fetch("id"), {})
    rescue Exception
      index.query("ROLLBACK") if reader
      raise
    ensure
      reader&.close
    end

    def namespace
      @namespace ||=
        "discord:#{archive.fetch("manifest").fetch("guild_id")}:#{Digest::SHA256.hexdigest(archive.fetch("manifest").fetch("archive_id"))[0, 24]}"
    end
  end
end
