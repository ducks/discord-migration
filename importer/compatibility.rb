# frozen_string_literal: true

module DiscordMigration
  # The importers call core internals, not a stable API. Rather than pin one core
  # revision, preflight requires a minimum version and checks that every internal
  # still exists with the arguments used here, so a release that renamed or reshaped
  # one fails before anything is written, naming what changed.
  module Compatibility
    # The oldest core the importer suites have passed against.
    MINIMUM_VERSION = "2026.11.0-latest"

    # [label, receiver, method, positional arguments passed, keywords passed]
    # A receiver given as a string is a class or module whose instance method is used.
    TOPICS = [
      ["ImportScripts::Base#create_user", "ImportScripts::Base", :create_user, 2],
      ["ImportScripts::Base#create_post", "ImportScripts::Base", :create_post, 2],
      ["UploadCreator.new", "UploadCreator", :initialize, 2, [:type]],
      ["UploadCreator#create_for", "UploadCreator", :create_for, 1],
      ["UploadValidator#validate", "UploadValidator", :validate, 1],
      ["UploadMarkdown#to_markdown", "UploadMarkdown", :to_markdown, 0, [:display_name]],
      ["UsernameValidator#valid_format?", "UsernameValidator", :valid_format?, 0],
      ["Guardian#can_see?", "Guardian", :can_see?, 1],
      ["PrettyText.cook", -> { PrettyText }, :cook, 1],
      [
        "DiscourseTagging.tag_topic_by_names",
        -> { DiscourseTagging },
        :tag_topic_by_names,
        3,
        [:append],
      ],
      ["FileStore::S3Store#download_file", "FileStore::S3Store", :download_file, 2],
    ].freeze
    TOPIC_SETTINGS = %i[
      disable_emails
      tagging_enabled
      max_tag_length
      secure_uploads
      secure_uploads_pm_only
      authorized_extensions
      max_post_length
      max_topic_title_length
    ].freeze

    CHAT = [
      [
        "UploadReference.ensure_exist!",
        -> { UploadReference },
        :ensure_exist!,
        0,
        %i[upload_ids target_type target_id],
      ],
      ["SearchIndexer.index", -> { SearchIndexer }, :index, 1],
    ].freeze
    CHAT_SETTINGS = %i[
      chat_enabled
      enable_public_channels
      chat_channel_retention_days
      chat_maximum_message_length
    ].freeze

    CLAIM = [
      ["UserMerger.new", "UserMerger", :initialize, 2],
      ["UserMerger#merge!", "UserMerger", :merge!, 0],
    ].freeze

    def self.check!(interfaces, settings = [])
      unless Discourse.has_needed_version?(Discourse::VERSION::STRING, MINIMUM_VERSION)
        raise "Discourse #{Discourse::VERSION::STRING} is older than the supported minimum #{MINIMUM_VERSION}"
      end
      missing = interfaces.reject { |interface| available?(*interface) }.map(&:first)
      missing +=
        settings.reject { |name| SiteSetting.respond_to?(name) }.map { |n| "site setting #{n}" }
      return if missing.empty?
      raise "this Discourse (#{Discourse::VERSION::STRING}, #{Discourse.git_version}) changed " \
              "interfaces the importer uses: #{missing.join(", ")}"
    end

    def self.available?(_label, receiver, name, positional, keywords = [])
      method =
        if receiver.is_a?(String)
          owner = receiver.safe_constantize
          if owner&.method_defined?(name) || owner&.private_method_defined?(name)
            owner.instance_method(name)
          else
            nil
          end
        else
          owner = receiver.call
          owner.respond_to?(name) ? owner.method(name) : nil
        end
      !method.nil? && accepts?(method.parameters, positional, keywords)
    rescue NameError
      false
    end

    # Whether a call with this many positional arguments and these keywords binds.
    # Keywords given to a method without keyword parameters land in a trailing
    # optional hash, as UploadCreator's opts do.
    def self.accepts?(parameters, positional, keywords)
      kinds = parameters.map(&:first)
      named = parameters.filter_map { |kind, n| n if %i[key keyreq].include?(kind) }
      takes_keywords = !named.empty? || kinds.include?(:keyrest)
      positional += 1 if !keywords.empty? && !takes_keywords
      required = kinds.count(:req)
      optional = kinds.count(:opt)
      return false if positional < required
      return false if !kinds.include?(:rest) && positional > required + optional
      if takes_keywords
        return false if keywords.any? { |k| !kinds.include?(:keyrest) && !named.include?(k) }
        required_keys = parameters.filter_map { |kind, n| n if kind == :keyreq }
        return false if (required_keys - keywords).any?
      end
      true
    end
  end
end
