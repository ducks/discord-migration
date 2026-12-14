# frozen_string_literal: true
require_relative "discourse"

module DiscordMigration
  class ChatImporter < Importer
    Reference = Data.define(:id, :url)

    def destination
      "chat"
    end

    def preflight
      report = super
      Compatibility.check!(Compatibility::CHAT, Compatibility::CHAT_SETTINGS)
      raise "enable Discourse chat before import" unless SiteSetting.chat_enabled
      raise "enable public chat channels before import" unless SiteSetting.enable_public_channels
      unless SiteSetting.chat_channel_retention_days == 0
        raise "set chat_channel_retention_days to 0 before importing historical messages"
      end
      bundle
        .plan
        .fetch("categories")
        .each_key do |id|
          source = bundle.archive.fetch("channels").fetch(id)
          unless bundle.plan.fetch("categories").fetch(id).fetch("audience") ==
                   source.fetch("audience")
            raise "chat source audience mismatch"
          end
          if source.fetch("name").length > SiteSetting.max_topic_title_length
            raise "channel name exceeds target limit"
          end
          next unless source.fetch("kind") == "thread"
          if source.fetch("name").length > Chat::Thread::MAX_TITLE_LENGTH
            raise "thread title exceeds target limit"
          end
          parent = bundle.archive.fetch("channels").fetch(source.fetch("parent_id"))
          mapping = bundle.plan.fetch("categories").fetch(id)
          parent_mapping = bundle.plan.fetch("categories").fetch(parent.fetch("id"))
          unless source.fetch("audience") == parent.fetch("audience") &&
                   mapping.values_at("target_key", "public", "target_group_ids") ==
                     parent_mapping.values_at("target_key", "public", "target_group_ids")
            raise "chat thread must share its parent's reviewed audience and category"
          end
        end
      each_part do |id, _, _, body|
        if body.length > SiteSetting.chat_maximum_message_length
          raise "message exceeds chat limit; explicitly split it in review"
        end
      end
      report
    end

    def execute
      verify if PluginStore.get(bundle.namespace, "complete")
      super
    end

    def each_part
      bundle
        .plan
        .fetch("topics")
        .each do |topic|
          topic
            .fetch("message_ids")
            .each do |id|
              chunks_for(id).each_with_index do |body, index|
                yield id, part_key(id, index), index, body
              end
            end
        end
    end

    def channel_source(id)
      source = bundle.archive.fetch("channels").fetch(id)
      source.fetch("kind") == "thread" ? source.fetch("parent_id") : id
    end

    def channel_for(id)
      find_marker(Chat::Channel, "channel", channel_source(id)) ||
        raise("missing chat channel #{id}")
    end

    def import_posts
      bundle
        .plan
        .fetch("categories")
        .each_key do |id|
          source = bundle.archive.fetch("channels").fetch(id)
          next if source.fetch("kind") == "thread"
          channel = find_marker(Chat::Channel, "channel", id)
          unless channel
            Chat::Channel.transaction do
              channel =
                Chat::CategoryChannel.new(
                  chatable: @categories.fetch(id),
                  name: source.fetch("name"),
                  threading_enabled: true,
                  auto_join_users: false,
                  allow_channel_wide_mentions: false,
                )
              channel.custom_fields["import_id"] = marker("channel", id)
              channel.save!
              checkpoint("channel", id, channel.id)
            end
          end
          check_channel(channel, id)
        end
      each_part do |id, key, index, body|
        source = bundle.archive.fetch("messages").fetch(id)
        channel = channel_for(source.fetch("channel_id"))
        message = find_marker(Chat::Message, "message", key)
        if message
          check_message(message, source, channel, index)
        else
          Chat::Message.transaction do
            raw = body.dup
            raw += attachment_markdown(source) if index.zero?
            raw = "[Empty Discord message]" if raw.strip.empty?
            message =
              Chat::Message.new(
                chat_channel: channel,
                user: @users.fetch(source.fetch("author_id")),
                message: raw,
                created_at: Time.iso8601(source.fetch("created_at")),
              )
            prepare_body(message)
            message.custom_fields["import_id"] = marker("message", key)
            message.custom_fields["discord_source_id"] = id
            message.custom_fields["discord_source_metadata"] = source.to_json
            message.custom_fields["discord_part_index"] = index.to_s
            message.custom_fields["discord_import_base_raw"] = raw
            message.custom_fields["discord_import_raw_sha256"] = Digest::SHA256.hexdigest(raw)
            # Historical duplicates and suspended staged authors are intentional. The live
            # creation service broadcasts, joins users and schedules notifications.
            message.save!(validate: false)
            message.save_custom_fields
            checkpoint("message", key, message.id)
          end
        end
        @posts[id] = Reference.new(message.id, message.url) if index.zero?
        @part_posts[key] = Reference.new(message.id, message.url)
        remember_part(id, index, message.id)
      end
    end

    def prepare_body(message)
      if message.message.length > SiteSetting.chat_maximum_message_length
        raise "rendered message exceeds chat limit"
      end
      message.cook
      raise "cooked message exceeds chat limit" if message.cooked.length > 20_000
      message.excerpt = message.build_excerpt
    end

    def rendered_chat(message)
      id = message.custom_fields.fetch("discord_source_id")
      source = bundle.archive.fetch("messages").fetch(id)
      first = message.custom_fields.fetch("discord_part_index") == "0"
      Fidelity.render(
        message.custom_fields.fetch("discord_import_base_raw"),
        first ? source : source.merge("reply_to" => nil, "embeds" => [], "source_type" => 0),
        guild_id: bundle.archive.fetch("manifest").fetch("guild_id"),
        posts: @posts,
        users: @users,
        raw_source: first ? raw_source(source) : {},
        reply_author: first ? reply_author(source) : nil,
      ).first
    end

    def finalize_fidelity
      import_threads
      each_part do |id, key, index, _|
        message = Chat::Message.find(@part_posts.fetch(key).id)
        reference = Reference.new(message.id, message.url)
        @posts[id] = reference if index.zero?
        @part_posts[key] = reference
      end
      Tempfile.create("discord-chat-render-") do |file|
        @part_posts.each_value do |reference|
          message = Chat::Message.find(reference.id)
          message.message = rendered_chat(message)
          prepare_body(message)
          file.puts(JSON.generate([message.id, message.message, message.cooked, message.excerpt]))
        end
        file.rewind
        file.each_line do |line|
          id, raw, cooked, excerpt = JSON.parse(line)
          Chat::Message.transaction do
            message = Chat::Message.find(id)
            message.update_columns(
              message: raw,
              cooked: cooked,
              excerpt: excerpt,
              cooked_version: Chat::Message::BAKED_VERSION,
            )
            message.custom_fields["discord_import_raw_sha256"] = Digest::SHA256.hexdigest(raw)
            message.save_custom_fields
            source =
              bundle
                .archive
                .fetch("messages")
                .fetch(message.custom_fields.fetch("discord_source_id"))
            if message.custom_fields.fetch("discord_part_index") == "0"
              upload_ids =
                source
                  .fetch("attachment_ids")
                  .filter_map do |attachment_id|
                    PluginStore.get(bundle.namespace, "upload:#{attachment_id}")
                  end
              UploadReference.ensure_exist!(
                upload_ids: upload_ids,
                target_type: Chat::Message.polymorphic_name,
                target_id: message.id,
              )
            end
            SearchIndexer.index(message)
          end
        end
      end
      @part_posts.each_value do |reference|
        message = Chat::Message.find(reference.id)
        message.update_columns(in_reply_to_id: expected_reply(message))
      end
      bundle
        .plan
        .fetch("categories")
        .each_key do |id|
          next if bundle.archive.fetch("channels").fetch(id).fetch("kind") == "thread"
          channel = channel_for(id)
          channel.update_columns(
            messages_count: channel.chat_messages.count,
            last_message_id: channel.latest_not_deleted_message_id,
          )
        end
    end

    def import_threads
      bundle
        .plan
        .fetch("categories")
        .each_key do |id|
          source = bundle.archive.fetch("channels").fetch(id)
          next unless source.fetch("kind") == "thread"
          ids = thread_messages(id)
          next if ids.empty?
          Chat::Thread.transaction do
            first = Chat::Message.find(ids.first)
            thread = find_marker(Chat::Thread, "thread", id)
            unless thread
              thread =
                Chat::Thread.new(
                  channel: first.chat_channel,
                  original_message: first,
                  original_message_user: first.user,
                  title: source.fetch("name"),
                  created_at: first.created_at,
                  status:
                    (
                      if source.fetch("archived")
                        :archived
                      else
                        (source.fetch("locked") ? :read_only : :open)
                      end
                    ),
                )
              thread.custom_fields["import_id"] = marker("thread", id)
              thread.save!
              checkpoint("thread", id, thread.id)
            end
            unless thread.channel_id == first.chat_channel_id &&
                     thread.original_message_id == first.id && thread.title == source.fetch("name")
              raise "target thread changed"
            end
            ids.each_slice(100) do |batch|
              Chat::Message.where(id: batch).update_all(thread_id: thread.id)
            end
            thread.update_columns(last_message_id: ids.last, replies_count: ids.size - 1)
            Chat::Thread.clear_caches!([thread.id])
          end
        end
    end

    def thread_messages(channel_id)
      kind = "thread:#{channel_id}"
      unless working_index.map("thread_lists").key?(channel_id)
        after = nil
        position = 0
        loop do
          condition = after ? " AND (seconds,nanos,numeric_id)>(?,?,?)" : ""
          rows =
            bundle.index.query(
              "SELECT id,seconds,nanos,numeric_id FROM members WHERE channel=?#{condition} ORDER BY seconds,nanos,numeric_id LIMIT 16",
              channel_id,
              *(after || []),
            )
          break if rows.empty?
          rows.each do |id, *_|
            chunks_for(id).each_index do |i|
              working_index.add(kind, position, @part_posts.fetch(part_key(id, i)).id)
              position += 1
            end
          end
          after = rows.last.drop(1)
        end
        working_index.map("thread_lists")[channel_id] = true
      end
      working_index.array(kind)
    end

    def expected_reply(message)
      return unless message.custom_fields.fetch("discord_part_index") == "0"
      source =
        bundle.archive.fetch("messages").fetch(message.custom_fields.fetch("discord_source_id"))
      reference = @posts[source["reply_to"]]
      return unless reference
      parent = Chat::Message.find(reference.id)
      if parent.chat_channel_id == message.chat_channel_id &&
           parent.thread_id == message.thread_id && parent.id != message.id
        parent.id
      end
    end

    def check_channel(channel, source_id)
      unless channel.is_a?(Chat::CategoryChannel) &&
               channel.chatable_id == @categories.fetch(source_id).id && !channel.deleted_at &&
               channel.threading_enabled && !channel.auto_join_users &&
               channel.name == bundle.archive.fetch("channels").fetch(source_id).fetch("name")
        raise "target chat channel changed"
      end
      verify_staging(channel.chatable)
    end

    def check_message(message, source, channel, index)
      unless !message.deleted_at && message.chat_channel_id == channel.id &&
               message.user_id == @users.fetch(source.fetch("author_id")).id &&
               message.created_at == Time.iso8601(source.fetch("created_at")) &&
               message.custom_fields["discord_part_index"] == index.to_s &&
               message.custom_fields["discord_import_raw_sha256"] ==
                 Digest::SHA256.hexdigest(message.message)
        raise "target chat message changed"
      end
    end

    def verify(approved_audience: false)
      @approved_audience = approved_audience
      preflight
      bundle
        .plan
        .fetch("identities")
        .each do |id, mapping|
          @users[id] = (
            if mapping.fetch("kind") == "existing"
              User.find(mapping.fetch("target_user_id"))
            else
              find_marker(User, "user", id)
            end
          )
          raise "missing target user" unless @users[id]
        end
      bundle
        .plan
        .fetch("categories")
        .each do |id, mapping|
          @categories[id] = find_marker(Category, "category", mapping.fetch("target_key")) ||
            raise("missing target category")
        end
      each_part do |id, key, index, _|
        message = find_marker(Chat::Message, "message", key) || raise("missing target chat message")
        @posts[id] = Reference.new(message.id, message.url) if index.zero?
        @part_posts[key] = Reference.new(message.id, message.url)
        remember_part(id, index, message.id)
      end
      reconcile
    end

    def reconcile
      working_index.query(
        "DELETE FROM records WHERE kind IN ('report_media','report_channels','report_channel_counts','checked_channels')",
      )
      channels = working_index.map("report_channels")
      bundle
        .plan
        .fetch("categories")
        .each_key do |id|
          channel = channel_for(id)
          check_channel(channel, channel_source(id))
          channels[id] = channel.id
        end
      bundle
        .plan
        .fetch("categories")
        .each_key do |id|
          source = bundle.archive.fetch("channels").fetch(id)
          next unless source.fetch("kind") == "thread"
          ids = thread_messages(id)
          next if ids.empty?
          thread = find_marker(Chat::Thread, "thread", id) || raise("missing target thread")
          status =
            source.fetch("archived") ? "archived" : (source.fetch("locked") ? "read_only" : "open")
          unless thread.channel_id == channels.fetch(id) &&
                   thread.original_message_id == ids.first && thread.last_message_id == ids.last &&
                   thread.replies_count == ids.size - 1 && thread.title == source.fetch("name") &&
                   thread.status == status
            raise "target chat thread changed"
          end
        end
      media = working_index.map("report_media")
      channel_counts = working_index.map("report_channel_counts")
      each_part do |id, key, index, _|
        message = Chat::Message.find(@part_posts.fetch(key).id)
        source = bundle.archive.fetch("messages").fetch(id)
        check_message(message, source, channel_for(source.fetch("channel_id")), index)
        channel_counts[message.chat_channel_id] = channel_counts.fetch(message.chat_channel_id, 0) +
          1
        raise "target chat fidelity changed" unless message.message == rendered_chat(message)
        raise "target chat reply changed" unless message.in_reply_to_id == expected_reply(message)
        expected_thread =
          if bundle.archive.fetch("channels").fetch(source.fetch("channel_id")).fetch("kind") ==
               "thread"
            find_marker(Chat::Thread, "thread", source.fetch("channel_id")) ||
              raise("missing target thread")
          end
        raise "target thread membership changed" unless message.thread_id == expected_thread&.id
        expected_uploads = []
        (index.zero? ? source.fetch("attachment_ids") : []).each do |attachment_id|
          attachment = bundle.archive.fetch("attachments").fetch(attachment_id)
          next unless attachment.fetch("status").fetch("state") == "downloaded"
          upload = Upload.find(PluginStore.get(bundle.namespace, "upload:#{attachment_id}"))
          raise "target attachment became public" unless upload.secure?
          observed = binary_evidence(upload, attachment).stringify_keys
          unless observed == PluginStore.get(bundle.namespace, "upload-evidence:#{attachment_id}")
            raise "target binary changed"
          end
          media[attachment_id] = observed.merge("upload_id" => upload.id)
          expected_uploads << upload.id
        end
        unless message.uploads.limit(expected_uploads.size + 1).pluck(:id).sort ==
                 expected_uploads.uniq.sort
          raise "target chat uploads changed"
        end
      end
      checked = working_index.map("checked_channels")
      channels.each_value do |id|
        next if checked.key?(id)
        checked[id] = true
        expected = channel_counts.fetch(id, 0)
        unless Chat::Message.where(chat_channel_id: id).count == expected
          raise "unexpected target chat messages"
        end
      end
      {
        hash: bundle.hash,
        destination: destination,
        messages: @posts.transform_values(&:id),
        message_urls: @posts.transform_values(&:url),
        channels: channels,
        users: @users.transform_values(&:id),
        categories: @categories.transform_values(&:id),
        parts: @part_posts.transform_values(&:id),
        media: media,
        staging: !@approved_audience,
        exclusions: bundle.plan.fetch("exclusions"),
        accepted_losses: bundle.plan.fetch("acknowledgements"),
      }
    end
  end
end

DiscordMigration::ChatImporter.prepend(DiscordMigration::UncachedOperations)
