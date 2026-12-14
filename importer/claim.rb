# frozen_string_literal: true
require_relative "compatibility"

module DiscordMigration
  # Hands imported history to members who sign up with Discord login. Core treats a
  # staged account as unregistered at Discord login and only reuses staged accounts by
  # email, which placeholders do not have, so a member's sign-up creates a new account.
  # This step finds placeholders whose recorded Discord user ID now belongs to a real
  # account through core's Discord login and merges them with core's UserMerger.
  # Discord proves the identity; names and emails are never compared.
  #
  # Run after cutover only: merging rewrites mentions of the placeholder username.
  module Claim
    PROVIDER = "discord"
    MARKERS = %w[import_id discord_source_id discord_source_kind].freeze

    def self.call(apply: false)
      Compatibility.check!(Compatibility::CLAIM)
      claims = []
      placeholders.each do |placeholder|
        source_id = placeholder.custom_fields["discord_source_id"]
        account =
          UserAssociatedAccount.find_by(provider_name: PROVIDER, provider_uid: source_id)&.user
        next if account.nil? || account.id == placeholder.id || account.staged?

        claim = {
          discord_id: source_id,
          placeholder_id: placeholder.id,
          placeholder_username: placeholder.username,
          user_id: account.id,
          username: account.username,
          posts: placeholder.posts.count,
        }
        merge(placeholder, account) if apply
        claims << claim
      end
      { applied: apply, claims: claims }
    end

    # Staged accounts this importer created: they carry both its marker and a Discord ID.
    def self.placeholders
      ids =
        UserCustomField
          .where(name: "import_id")
          .where("value LIKE ?", "%:user:%")
          .where(
            user_id:
              UserCustomField.where(name: "discord_source_id").where.not(value: [nil, ""]).select(
                :user_id,
              ),
          )
          .pluck(:user_id)
      User.where(id: ids, staged: true).order(:id).to_a
    end

    def self.merge(placeholder, account)
      markers = placeholder.custom_fields.slice(*MARKERS)
      marker = markers.fetch("import_id")
      namespace = marker.delete_suffix(":user:#{markers.fetch("discord_source_id")}")
      raise "unexpected placeholder marker" if namespace == marker

      UserMerger.new(placeholder, account).merge!
      # The marker and checkpoint follow the history, so a rerun of the importer finds
      # the member's account instead of recreating the placeholder.
      account.custom_fields.merge!(markers)
      account.custom_fields["discord_claimed_at"] = Time.now.utc.iso8601
      account.save_custom_fields(true)
      PluginStore.set(namespace, "user:#{markers.fetch("discord_source_id")}", account.id)
    end
  end
end
