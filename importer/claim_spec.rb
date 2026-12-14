# frozen_string_literal: true
require "rails_helper"
require_relative "claim"

RSpec.describe DiscordMigration::Claim do
  def placeholder(discord_id, username)
    user =
      Fabricate(
        :user,
        username: username,
        staged: true,
        active: false,
        suspended_at: Time.now.utc,
        suspended_till: Time.utc(3000),
      )
    user.custom_fields["import_id"] = "discord-test:user:#{discord_id}"
    user.custom_fields["discord_source_id"] = discord_id
    user.custom_fields["discord_source_kind"] = "user"
    user.save_custom_fields(true)
    user
  end

  def discord_member(discord_id, username)
    user = Fabricate(:user, username: username)
    UserAssociatedAccount.create!(provider_name: "discord", provider_uid: discord_id, user: user)
    user
  end

  it "merges a placeholder into the member who signed up with that Discord ID" do
    imported = placeholder("111", "priya")
    post = Fabricate(:post, user: imported)
    member = discord_member("111", "priya-real")

    preview = described_class.call
    expect(preview[:applied]).to eq(false)
    expect(preview[:claims].map { |c| [c[:discord_id], c[:user_id], c[:posts]] }).to eq(
      [["111", member.id, 1]],
    )
    expect(post.reload.user_id).to eq(imported.id)

    result = described_class.call(apply: true)
    expect(result[:claims].size).to eq(1)
    expect(post.reload.user_id).to eq(member.id)
    expect(User.exists?(imported.id)).to eq(false)
    member.reload
    expect(member.custom_fields["import_id"]).to eq("discord-test:user:111")
    expect(member.custom_fields["discord_claimed_at"]).to be_present
    expect(PluginStore.get("discord-test", "user:111")).to eq(member.id)
    expect(UserAssociatedAccount.find_by(provider_uid: "111").user_id).to eq(member.id)

    # Idempotent: nothing left to claim.
    expect(described_class.call(apply: true)[:claims]).to eq([])
  end

  it "leaves placeholders alone without a matching real Discord account" do
    unclaimed = placeholder("222", "marco")
    other = placeholder("333", "jun")
    # A Discord login still pointing at a staged account is not a sign-up.
    UserAssociatedAccount.create!(provider_name: "discord", provider_uid: "333", user: other)
    # A different provider with the same ID proves nothing.
    UserAssociatedAccount.create!(
      provider_name: "github",
      provider_uid: "222",
      user: Fabricate(:user),
    )
    # A staged user without the importer's marker is never touched.
    stray = Fabricate(:user, staged: true)
    stray.custom_fields["discord_source_id"] = "444"
    stray.save_custom_fields(true)
    discord_member("444", "stray-real")

    expect(described_class.call(apply: true)[:claims]).to eq([])
    expect(User.exists?(unclaimed.id) && User.exists?(other.id) && User.exists?(stray.id)).to eq(
      true,
    )
  end
end
