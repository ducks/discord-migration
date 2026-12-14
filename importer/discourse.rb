# frozen_string_literal: true
# Load from rails runner after Discourse has booted.
require_relative "bundle"
require_relative "fidelity"
require_relative "compatibility"
require File.join(Rails.root, "script/import_scripts/base")

module DiscordMigration
  class Importer < ImportScripts::Base
    # Topics holding a message the grouping model was unsure about, for staff to move or
    # merge after import. The planner records those messages with an "uncertain" reason.
    REVIEW_TAG = "uncertain-grouping"
    PostReference = Data.define(:id, :topic_id, :post_number, :url)
    attr_reader :bundle, :working_index

    def initialize(bundle)
      # The only inherited writers used here, create_user/create_post, do not use
      # Base's global LookupContainer or uploader. Loading them scales with the target.
      preload_i18n
      @bbcode_to_md = false
      @bundle = bundle
      @working_index = RecordIndex.new
      @users = ModelMap.new(working_index, "users", User)
      @categories = ModelMap.new(working_index, "categories", Category)
      reference = destination == "chat" ? self.class::Reference : PostReference
      @posts = ReferenceMap.new(working_index, "posts", reference)
      @part_posts = ReferenceMap.new(working_index, "part_posts", reference)
      @parts = PartMap.new(working_index, "parts")
    end

    def close
      @working_index&.close
    end

    def preload_i18n
      I18n.t("uncategorized_category_name")
      ActiveSupport::Inflector.transliterate("test")
    end

    def destination
      "topics"
    end

    def preflight
      unless bundle.plan.fetch("destination", "topics") == destination
        raise "bundle destination mismatch"
      end
      Compatibility.check!(Compatibility::TOPICS, Compatibility::TOPIC_SETTINGS)
      unless bundle.approval.fetch("target_id") == Discourse.base_url
        raise "approval belongs to another target"
      end
      raise "disable outbound email before import" unless SiteSetting.disable_emails == "yes"
      raise "disable active webhooks before import" if WebHook.where(active: true).exists?
      if !SiteSetting.tagging_enabled && bundle.plan.fetch("topics").any? { |t| needs_review?(t) }
        raise "enable tagging: uncertain groupings are tagged #{REVIEW_TAG}"
      end
      if REVIEW_TAG.length > SiteSetting.max_tag_length
        raise "max_tag_length must allow the #{REVIEW_TAG} tag"
      end
      media_ids = working_index.map("preflight_media")
      imported_ids =
        bundle
          .index
          .map("accounted")
          .each_key
          .lazy
          .reject { |id| bundle.plan.fetch("exclusions").key?(id) }
      imported_ids.each do |id|
        bundle
          .archive
          .fetch("messages")
          .fetch(id)
          .fetch("attachment_ids")
          .each { |media| media_ids[media] = true }
      end
      media_ids.each_key do |id|
        media = bundle.archive.fetch("attachments").fetch(id)
        next unless media.fetch("status").fetch("state") == "downloaded"
        unless SiteSetting.secure_uploads && !SiteSetting.secure_uploads_pm_only &&
                 Discourse.store.external?
          raise "attachment staging requires secure external uploads; local upload URLs are public"
        end
        candidate =
          Upload.new(
            original_filename: media.fetch("filename"),
            filesize: media.fetch("declared_bytes"),
          )
        UploadValidator.new.validate(candidate)
        if candidate.errors.any?
          raise "target upload policy rejects #{id}: #{candidate.errors.full_messages.join(", ")}"
        end
      end
      if imported_ids.any? { |id|
           source_body(bundle.archive.fetch("messages").fetch(id)).include?("||")
         }
        sample = Nokogiri::HTML5.fragment(PrettyText.cook("[spoiler]test[/spoiler]"))
        unless sample.css(".spoiler").text.strip == "test"
          raise "target spoiler rendering unavailable; enable bundled spoiler-alert"
        end
      end
      previous = PluginStore.get(bundle.namespace, "bundle")
      if previous && previous.fetch("hash") != bundle.hash
        raise "changed bundle requires a reviewed delta"
      end
      bundle
        .plan
        .fetch("categories")
        .each_value do |mapping|
          if mapping.fetch("audience").empty? || mapping.fetch("audience").include?("unknown")
            raise "unknown source audience"
          end
          ids = mapping.fetch("target_group_ids")
          raise "restricted audience needs groups" unless mapping.fetch("public") || !ids.empty?
          raise "unknown target group" unless Group.where(id: ids).count == ids.uniq.size
          if !mapping.fetch("public") && ids.include?(Group::AUTO_GROUPS[:everyone])
            raise "everyone is not a restricted audience"
          end
        end
      bundle
        .plan
        .fetch("identities")
        .each do |id, identity|
          if identity.fetch("kind") == "existing"
            raise "target user missing" unless User.exists?(identity.fetch("target_user_id"))
          elsif identity.fetch("kind") == "placeholder"
            existing = find_marker(User, "user", id)
            if !existing && User.find_by(username_lower: identity.fetch("username").downcase)
              raise "placeholder username already exists"
            end
            unless UsernameValidator.new(identity.fetch("username")).valid_format?
              raise "placeholder username invalid"
            end
          else
            raise "unsupported identity mapping"
          end
        end
      bundle
        .plan
        .fetch("topics")
        .each do |topic|
          if destination == "topics" &&
               topic.fetch("message_ids").sum { |id| chunks_for(id).size } >
                 bundle.plan.fetch("target_limits").fetch("topic_posts")
            raise "topic exceeds target post limit"
          end
          if destination == "topics" &&
               topic.fetch("title").length > SiteSetting.max_topic_title_length
            raise "topic title exceeds target limit"
          end
          topic
            .fetch("message_ids")
            .each do |id|
              if chunks_for(id).any? { |body| body.length > SiteSetting.max_post_length }
                raise "post exceeds target limit"
              end
            end
        end
      {
        destination: destination,
        bundle: bundle.hash,
        target: Discourse.base_url,
        discourse_version: Discourse::VERSION::STRING,
        discourse_revision: Discourse.git_version,
        messages: bundle.plan.fetch("topics").sum { |t| t.fetch("message_ids").size },
        topics: bundle.plan.fetch("topics").size,
        target_posts:
          bundle
            .plan
            .fetch("topics")
            .sum { |topic| topic.fetch("message_ids").sum { |id| chunks_for(id).size } },
        staging: "staff only",
        writes: false,
      }
    end

    def execute
      preflight
      # One importer per source lineage. Entity markers and checkpoints share DB transactions.
      lock = Digest::SHA256.hexdigest(bundle.namespace)[0, 15].to_i(16)
      locked = DB.query_single("SELECT pg_try_advisory_lock(:key)", key: lock).first
      raise "another importer holds the source lineage lock" unless locked
      begin
        preflight
        PluginStore.set(
          bundle.namespace,
          "bundle",
          { hash: bundle.hash, target: Discourse.base_url },
        )
        $stderr.puts("import phase=users")
        import_users
        $stderr.puts("import phase=categories")
        import_categories
        $stderr.puts("import phase=posts")
        import_posts
        $stderr.puts("import phase=reconciliation")
        finalize_fidelity
        report = reconcile
        PluginStore.set(
          bundle.namespace,
          "complete",
          {
            hash: bundle.hash,
            destination: destination,
            messages: @posts.size,
            parts: @part_posts.size,
          },
        )
        report
      ensure
        DB.exec("SELECT pg_advisory_unlock(:key)", key: lock)
      end
    end

    def verify(approved_audience: false)
      @approved_audience = approved_audience
      preflight
      bundle
        .plan
        .fetch("identities")
        .each do |id, mapping|
          @users[id] = if mapping.fetch("kind") == "existing"
            User.find(mapping.fetch("target_user_id"))
          else
            find_marker(User, "user", id) || raise("missing target user #{id}")
          end
        end
      bundle
        .plan
        .fetch("categories")
        .each do |id, mapping|
          @categories[id] = find_marker(Category, "category", mapping.fetch("target_key")) ||
            raise("missing target category #{id}")
        end
      bundle
        .plan
        .fetch("topics")
        .each do |topic|
          topic
            .fetch("message_ids")
            .each do |id|
              chunks_for(id).each_index do |index|
                key = part_key(id, index)
                post = find_marker(Post, "post", key) || raise("missing target post #{key}")
                remember_post(id, key, index, post)
              end
            end
        end
      reconcile
    end

    def import_users
      bundle
        .plan
        .fetch("identities")
        .each do |id, identity|
          if identity.fetch("kind") == "existing"
            @users[id] = User.find(identity.fetch("target_user_id"))
            next
          end
          @users[id] = find_marker(User, "user", id)
          next if @users[id]
          User.transaction do
            source = bundle.archive.fetch("authors").fetch(id)
            user =
              create_user(
                {
                  username: identity.fetch("username"),
                  name: source.fetch("name"),
                  email: "#{Digest::SHA256.hexdigest(marker("user", id))}@discord.invalid",
                  active: false,
                  staged: true,
                  suspended_at: Time.now.utc,
                  suspended_till: Time.utc(3000),
                  custom_fields: {
                    "discord_source_kind" => source.fetch("kind"),
                    "discord_source_id" => id,
                  },
                },
                marker("user", id),
              )
            raise "failed to create placeholder #{id}" unless user.is_a?(User) && user.persisted?
            user.email_tokens.delete_all
            @users[id] = user
            checkpoint("user", id, user.id)
          end
        end
    end

    # The approved channel name, unless a top-level category already uses it (new sites
    # have General, for example). An existing category is never adopted by name.
    def category_name(requested, key)
      base = requested.strip[0, 40]
      candidates = [base, "#{base} (Discord)"].reject(&:empty?)
      candidates << "Discord #{Digest::SHA256.hexdigest(marker("category", key))[0, 12]}"
      candidates.find do |name|
        !Category.where(parent_category_id: nil).where("LOWER(name) = ?", name.downcase).exists?
      end || raise("no free category name for #{key}")
    end

    def import_categories
      bundle
        .plan
        .fetch("categories")
        .each do |source_id, mapping|
          key = mapping.fetch("target_key")
          category = find_marker(Category, "category", key)
          unless category
            Category.transaction do
              # Do not use Base#create_category: it can adopt an unrelated category by name.
              category =
                Category.new(
                  name: category_name(mapping.fetch("name"), key),
                  user_id: Discourse::SYSTEM_USER_ID,
                )
              category.set_permissions("staff" => CategoryGroup.permission_types[:full])
              category.custom_fields["import_id"] = marker("category", key)
              category.custom_fields["discord_requested_name"] = mapping.fetch("name")
              category.custom_fields["discord_approved_audience"] = mapping.to_json
              category.save!
              checkpoint("category", key, category.id)
            end
          end
          verify_staging(category)
          @categories[source_id] = category
        end
    end

    def chunks_for(id)
      bundle
        .plan
        .fetch("message_chunks", {})
        .fetch(id) { [source_body(bundle.archive.fetch("messages").fetch(id))] }
    end

    def part_key(id, index)
      index.zero? ? id : "#{id}:part:#{index + 1}"
    end

    def import_posts
      bundle
        .plan
        .fetch("topics")
        .each do |topic|
          target_topic = nil
          topic
            .fetch("message_ids")
            .each do |id|
              source = bundle.archive.fetch("messages").fetch(id)
              chunks_for(id).each_with_index do |body, index|
                key = part_key(id, index)
                post = find_marker(Post, "post", key)
                if post
                  raise "target post deleted" if post.deleted_at || post.topic.deleted_at
                  unless post.custom_fields["discord_import_raw_sha256"] ==
                           Digest::SHA256.hexdigest(post.raw)
                    raise "target post was changed"
                  end
                  unless post.user_id == @users.fetch(source.fetch("author_id")).id
                    raise "target post ownership changed"
                  end
                  if target_topic && post.topic_id != target_topic.id
                    raise "target topic membership changed"
                  end
                  unless post.topic.category_id == @categories.fetch(topic.fetch("channel_id")).id
                    raise "target category changed"
                  end
                else
                  Post.transaction do
                    raw = body.dup
                    raw += attachment_markdown(source) if index.zero?
                    raw = "[Empty Discord message]" if raw.strip.empty?
                    if raw.length > SiteSetting.max_post_length
                      raise "rendered post exceeds target limit"
                    end
                    fields = {
                      "discord_source_id" => id,
                      "discord_part_index" => index.to_s,
                      "discord_source_metadata" => source.to_json,
                    }
                    opts = {
                      user_id: @users.fetch(source.fetch("author_id")).id,
                      raw: raw,
                      created_at: Time.iso8601(source.fetch("created_at")),
                      skip_jobs: true,
                      skip_events: true,
                      custom_fields: fields,
                    }
                    if target_topic
                      opts[:topic_id] = target_topic.id
                    else
                      opts[:title] = topic.fetch("title")
                      opts[:category] = @categories.fetch(topic.fetch("channel_id")).id
                    end
                    post = create_post(opts, marker("post", key))
                    unless post.is_a?(Post) && post.persisted?
                      raise "post creation failed: #{post.inspect}"
                    end
                    post.custom_fields["discord_import_raw_sha256"] = Digest::SHA256.hexdigest(
                      post.raw,
                    )
                    post.custom_fields["discord_import_base_raw"] = post.raw
                    post.save_custom_fields
                    checkpoint("post", key, post.id)
                  end
                end
                target_topic ||= post.topic
                remember_post(id, key, index, post)
              end
            end
          tag_for_review(topic, target_topic) if target_topic && needs_review?(topic)
        end
    end

    def attachment_markdown(source)
      source
        .fetch("attachment_ids")
        .map do |id|
          attachment = bundle.archive.fetch("attachments").fetch(id)
          if attachment.fetch("status").fetch("state") == "downloaded"
            upload_id = PluginStore.get(bundle.namespace, "upload:#{id}")
            upload = Upload.find_by(id: upload_id) if upload_id
            unless upload
              upload =
                create_upload(
                  @users.fetch(source.fetch("author_id")).id,
                  bundle.verify_object(attachment.fetch("status")),
                  attachment.fetch("filename"),
                )
              unless upload&.persisted?
                raise "attachment upload failed: #{upload&.errors&.full_messages&.join(", ")}"
              end
              PluginStore.set(
                bundle.namespace,
                "upload-evidence:#{id}",
                binary_evidence(upload, attachment),
              )
              checkpoint("upload", id, upload.id)
            end
            "\n\n#{UploadMarkdown.new(upload).to_markdown(display_name: attachment.fetch("filename"))}"
          else
            "\n\n[Attachment unavailable: #{attachment.fetch("filename")}]"
          end
        end
        .join
    end

    def reply_author(source)
      parent = source["reply_to"] && bundle.archive.fetch("messages")[source["reply_to"]]
      parent && @users[parent.fetch("author_id")]
    end

    def rendered_part(post)
      id = post.custom_fields.fetch("discord_source_id")
      source = bundle.archive.fetch("messages").fetch(id)
      index = post.custom_fields.fetch("discord_part_index", "0").to_i
      source =
        source.merge("reply_to" => nil, "embeds" => [], "source_type" => 0) unless index.zero?
      raw, features =
        Fidelity.render(
          post.custom_fields.fetch("discord_import_base_raw"),
          source,
          guild_id: bundle.archive.fetch("manifest").fetch("guild_id"),
          posts: @posts,
          users: @users,
          raw_source: index.zero? ? raw_source(source) : {},
          at: [post.topic_id, post.post_number],
          reply_author: reply_author(source),
        )
      raw +=
        "\n\n[Continuation of Discord message #{id}, part #{index + 1}](#{@posts.fetch(id).url})" unless index.zero?
      [raw, features, source]
    end

    def create_upload(user_id, path, filename)
      # Base's uploader omits security context and can initially publish private files.
      Tempfile.create(["discord-source-upload-", File.extname(filename)]) do |file|
        File.open(path, "rb") { |source| IO.copy_stream(source, file) }
        file.rewind
        upload =
          UploadCreator.new(file, File.basename(filename), type: "composer").create_for(user_id)
        raise "upload was not created securely" if upload.persisted? && !upload.secure?
        upload
      end
    end

    def raw_source(source)
      bundle.raw_source(source)
    end

    def binary_evidence(upload, attachment)
      Tempfile.create("discord-target-verification") do |file|
        Discourse.store.download_file(upload, file.path)
        target_hash = Digest::SHA256.file(file.path).hexdigest
        source_hash = attachment.fetch("status").fetch("sha256")
        {
          source_sha256: source_hash,
          target_sha256: target_hash,
          target_bytes: File.size(file.path),
          transformation:
            (
              if target_hash == source_hash
                nil
              else
                "Discourse upload processing at #{Discourse.git_version}"
              end
            ),
        }
      end
    end

    def remember_post(id, key, index, post)
      reference = PostReference.new(post.id, post.topic_id, post.post_number, post.url)
      @posts[id] = reference if index.zero?
      @part_posts[key] = reference
      remember_part(id, index, post.id)
    end

    def remember_part(id, position, target)
      @parts[id] = true
      working_index.query(
        "INSERT INTO items VALUES(?,?,?) ON CONFLICT(kind,position) DO UPDATE SET value=excluded.value",
        "parts:#{id}",
        position,
        JSON.generate(target),
      )
    end

    def finalize_fidelity
      # Validate every rendered body before changing any posts, without retaining them all.
      Tempfile.create("discord-rendered-posts") do |prepared|
        @part_posts.each_value do |reference|
          post = Post.find(reference.id)
          raw, features, source = rendered_part(post)
          if raw.length > SiteSetting.max_post_length
            raise "fidelity rendering exceeds target post limit"
          end
          prepared.puts(JSON.generate([post.id, raw, features, source["reply_to"]]))
        end
        prepared.rewind
        prepared.each_line do |line|
          id, raw, features, reply_to = JSON.parse(line)
          post = Post.find(id)
          Post.transaction do
            parent = @posts[reply_to]
            reply_number = parent.post_number if parent && parent.topic_id == post.topic_id &&
              parent.post_number < post.post_number
            post.update_columns(
              raw: raw,
              cooked: post.cook(raw),
              reply_to_post_number: reply_number,
              baked_at: Time.now.utc,
              baked_version: Post::BAKED_VERSION,
            )
            post.link_post_uploads
            post.save_reply_relationships
            post.custom_fields["discord_import_raw_sha256"] = Digest::SHA256.hexdigest(raw)
            post.custom_fields["discord_preserved_features"] = features.to_json
            post.save_custom_fields
          end
        end
      end
    end

    def source_body(source)
      content = source.fetch("content")
      return content.fetch("value") if content.fetch("state") == "available"
      unless bundle.plan.fetch("acknowledgements").any_key_prefix?("content:#{source.fetch("id")}:")
        raise "unreviewed missing content"
      end
      "[Discord message content unavailable: #{content.fetch("value")}]"
    end

    def reconcile
      working_index.query(
        "DELETE FROM records WHERE kind IN ('report_media','report_channels','report_channel_counts','checked_channels')",
      )
      bundle
        .plan
        .fetch("topics")
        .each do |topic|
          first_id = topic.fetch("message_ids").first
          target_topic = @posts.fetch(first_id).topic_id
          expected_count = topic.fetch("message_ids").sum { |id| chunks_for(id).size }
          unless Post.where(topic_id: target_topic, deleted_at: nil).count == expected_count
            raise "unexpected target topic posts"
          end
          references =
            topic
              .fetch("message_ids")
              .lazy
              .flat_map do |id|
                chunks_for(id).each_index.lazy.map { |i| @part_posts.fetch(part_key(id, i)) }
              end
          references.each do |reference|
            raise "topic accounting mismatch" unless reference.topic_id == target_topic
            post = Post.find(reference.id)
            raise "target topic membership changed" unless post.topic_id == reference.topic_id
            source =
              bundle.archive.fetch("messages").fetch(post.custom_fields.fetch("discord_source_id"))
            raise "date changed" unless post.created_at == Time.iso8601(source.fetch("created_at"))
            raise "target post deleted" if post.deleted_at || post.topic.deleted_at
            unless post.user_id == @users.fetch(source.fetch("author_id")).id
              raise "target ownership changed"
            end
            unless post.custom_fields["discord_import_raw_sha256"] ==
                     Digest::SHA256.hexdigest(post.raw)
              raise "target post was changed"
            end
            expected_raw, _, part_source = rendered_part(post)
            parent = @posts[part_source["reply_to"]]
            expected_reply =
              (
                if parent && parent.topic_id == post.topic_id &&
                     parent.post_number < post.post_number
                  parent.post_number
                else
                  nil
                end
              )
            unless post.reply_to_post_number == expected_reply
              raise "target reply relationship changed"
            end
            raise "target fidelity mismatch" unless post.raw == expected_raw
            unless post.topic.category_id == @categories.fetch(topic.fetch("channel_id")).id
              raise "target category mismatch"
            end
            verify_staging(post.topic.category)
            attachment_ids =
              (
                if post.custom_fields.fetch("discord_part_index", "0") == "0"
                  source.fetch("attachment_ids")
                else
                  []
                end
              )
            expected =
              attachment_ids.filter_map do |id|
                unless bundle
                         .archive
                         .fetch("attachments")
                         .fetch(id)
                         .fetch("status")
                         .fetch("state") == "downloaded"
                  next
                end
                PluginStore.get(bundle.namespace, "upload:#{id}")
              end
            unless post.uploads.limit(expected.size + 1).pluck(:id).sort == expected.sort
              raise "target attachment references changed"
            end
            if post.uploads.where(secure: [false, nil]).exists?
              raise "target attachment became public"
            end
          end
        end
      media = working_index.map("report_media")
      @posts.each_key do |id|
        source = bundle.archive.fetch("messages").fetch(id)
        source
          .fetch("attachment_ids")
          .each do |id|
            attachment = bundle.archive.fetch("attachments").fetch(id)
            next if media.key?(id)
            next unless attachment.fetch("status").fetch("state") == "downloaded"
            upload = Upload.find(PluginStore.get(bundle.namespace, "upload:#{id}"))
            observed = binary_evidence(upload, attachment).stringify_keys
            saved = PluginStore.get(bundle.namespace, "upload-evidence:#{id}")
            unless saved && saved == observed
              raise "target binary changed or lacks creation evidence"
            end
            media[id] = observed.merge("upload_id" => upload.id)
          end
      end
      {
        hash: bundle.hash,
        target: Discourse.base_url,
        posts: @posts.transform_values(&:id),
        categories: @categories.transform_values(&:id),
        users: @users.transform_values(&:id),
        staging: !@approved_audience,
        audience_mode: @approved_audience ? "approved" : "staff staging",
        source_cutoff: bundle.archive.fetch("manifest").fetch("cutoff"),
        exclusions: bundle.plan.fetch("exclusions"),
        accepted_losses: bundle.plan.fetch("acknowledgements"),
        post_urls: @posts.transform_values(&:url),
        parts: @parts,
        preserved_features:
          @posts.transform_values do |reference|
            post = Post.find(reference.id)
            JSON.parse(post.custom_fields.fetch("discord_preserved_features", "[]"))
          end,
        media: media,
      }
    end

    def verify_staging(category)
      if @approved_audience
        source_id = @categories.source_for(category.id)
        mapping = bundle.plan.fetch("categories").fetch(source_id)
        if mapping.fetch("public")
          if category.read_restricted || !Guardian.new(nil).can_see?(category)
            raise "approved public audience not applied"
          end
        else
          expected = mapping.fetch("target_group_ids").uniq.sort
          actual = category.category_groups.limit(expected.size + 1).pluck(:group_id).uniq.sort
          unless category.read_restricted && expected == actual &&
                   !Guardian.new(nil).can_see?(category)
            raise "approved restricted audience not applied"
          end
        end
        return
      end
      unless category.read_restricted &&
               category.category_groups.limit(2).pluck(:group_id).sort ==
                 [Group::AUTO_GROUPS[:staff]]
        raise "staging category visibility changed"
      end
    end

    def marker(kind, id)
      "#{bundle.namespace}:#{kind}:#{id}"
    end

    def find_marker(model, kind, id)
      records =
        model
          .joins(:_custom_fields)
          .where(
            "#{model.table_name.singularize}_custom_fields" => {
              name: "import_id",
              value: marker(kind, id),
            },
          )
          .limit(2)
          .to_a
      raise "duplicate target import markers" if records.size > 1
      records.first
    end

    def needs_review?(topic)
      reasons = bundle.plan.fetch("assignment_reasons")
      topic.fetch("message_ids").any? { |id| reasons[id].to_s.start_with?("uncertain") }
    end

    # Tagged once, checkpointed, so staff removing the tag after fixing a topic sticks.
    def tag_for_review(topic, target_topic)
      return if PluginStore.get(bundle.namespace, "review_tag:#{topic.fetch("id")}")
      tagged =
        DiscourseTagging.tag_topic_by_names(
          target_topic,
          Guardian.new(Discourse.system_user),
          [REVIEW_TAG],
          append: true,
        )
      raise "tagging failed: #{target_topic.errors.full_messages.join(", ")}" unless tagged
      checkpoint("review_tag", topic.fetch("id"), target_topic.id)
    end

    def checkpoint(kind, id, target)
      PluginStore.set(bundle.namespace, "#{kind}:#{id}", target)
    end
  end
end

module DiscordMigration
  module UncachedOperations
    def preflight(...) = ActiveRecord::Base.uncached { super }
    def execute(...) = ActiveRecord::Base.uncached { super }
    def verify(...) = ActiveRecord::Base.uncached { super }
  end
  Importer.prepend(UncachedOperations)
end
