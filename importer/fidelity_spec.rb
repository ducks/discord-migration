# frozen_string_literal: true
require "rails_helper"
require "tmpdir"
require "fileutils"
require_relative "discourse"

RSpec.describe DiscordMigration::Fidelity do
  it "rewrites references and spoilers while keeping code and non-native data explicit" do
    user = Struct.new(:username).new("reader")
    post = Struct.new(:url).new("/t/example/42/3")
    body =
      "Hello <@20> ||secret|| <:wave:123>\nhttps://discord.com/channels/1/10/99\n```\n<@20> ||keep||\n```\n`<@20>` stays code\n    <@20>\n"
    rendered, features =
      described_class.render(
        body,
        { "id" => "100", "source_type" => 0, "reply_to" => "999", "embeds" => [] },
        guild_id: "1",
        posts: {
          "99" => post,
        },
        users: {
          "20" => user,
        },
        raw_source: {
          "reactions" => [{ "count" => 5 }],
          "poll" => {
            "question" => {
              "text" => "hello",
            },
          },
          "sticker_items" => [{ "id" => "123" }],
        },
      )
    expect(rendered).to include("@reader [spoiler]secret[/spoiler] [Discord emoji wave (123)]")
    expect(rendered).to include("/t/example/42/3")
    expect(rendered).to include("```\n<@20> ||keep||\n```", "`<@20>` stays code", "    <@20>")
    expect(rendered).to include(
      "_In reply to a Discord message that was not imported (999)_",
      '"count": 5',
    )
    expect(features).to contain_exactly("reactions", "poll", "sticker_items")
  end

  it "resolves same-topic and cross-topic replies after import without notifications or fabricated likes" do
    original = ENV.fetch("DISCORD_MIGRATION_TEST_BUNDLE", "/tmp/discord-migration-bundle") + "-text"
    SiteSetting.disable_emails = "yes"
    SiteSetting.spoiler_enabled = true
    Dir.mktmpdir("fidelity-bundle-") do |root|
      FileUtils.cp_r("#{original}/.", root)
      archive = JSON.parse(File.read("#{root}/archive.json"))
      ids = archive.fetch("messages").keys.sort
      archive["messages"][ids[0]]["content"][
        "value"
      ] = "Unicode café 日本語 <@20> ||hidden||\nhttps://discord.com/channels/999999999999999999/11/#{ids.last}\n```\n<@20> ||literal||\n```"
      archive["messages"][ids[0]]["embeds"] = [
        { "title" => "Preserved embed", "description" => "<script>bad</script>" },
      ]
      archive["messages"][ids[1]]["reply_to"] = ids.last
      plan = JSON.parse(File.read("#{root}/plan.json"))
      original_body = archive["messages"][ids[1]]["content"]["value"]
      split = original_body.length / 2
      plan["message_chunks"] = { ids[1] => [original_body[0...split], original_body[split..]] }
      bytes = JSON.generate(archive)
      File.write("#{root}/archive.json", bytes)
      plan["archive_hash"] = Digest::SHA256.hexdigest(bytes)
      bytes = JSON.generate(plan)
      File.write("#{root}/plan.json", bytes)
      approval = JSON.parse(File.read("#{root}/approval.json"))
      approval["plan_hash"] = Digest::SHA256.hexdigest(bytes)
      approval["target_id"] = Discourse.base_url
      File.write("#{root}/approval.json", JSON.generate(approval))
      bundle = DiscordMigration::Bundle.new(root)
      before_counts = [
        Notification.count,
        PostAction.count,
        Jobs::UserEmail.jobs.size,
        Jobs::PostAlert.jobs.size,
      ]
      report = DiscordMigration::Importer.new(bundle).execute
      first = Post.find(report[:posts].fetch(ids[0]))
      cross = Post.find(report[:posts].fetch(ids[1]))
      reply = Post.find(report[:posts].fetch(ids[2]))
      target = Post.find(report[:posts].fetch(ids.last))
      expect(first.raw).to include(target.url, "café 日本語", "[spoiler]hidden[/spoiler]")
      expect(Nokogiri::HTML5.fragment(first.cooked).css(".spoiler").text).to eq("hidden")
      expect(Nokogiri::HTML5.fragment(first.cooked).css("pre code").text).to include(
        "<@20> ||literal||",
      )
      expect(first.cooked).not_to include("<script>")
      expect(first.raw).to include("```\n<@20> ||literal||\n```")
      expect(cross.raw).to include(target.url)
      expect(report[:parts][ids[1]].size).to eq(2)
      continuation = Post.find(report[:parts][ids[1]].last)
      expect(continuation.topic_id).to eq(cross.topic_id)
      expect(continuation.raw).to include(cross.url)
      expect(continuation.user_id).to eq(cross.user_id)
      expect(continuation.created_at).to eq(cross.created_at)
      expect(cross.reply_to_post_number).to be_nil
      expect(reply.reply_to_post_number).to eq(first.post_number)
      # Discourse shows the native reply; only the cross-topic reply needs a link.
      expect(reply.raw).not_to include("In reply to")
      expect(cross.raw).to include("[In reply to")
      expect(cross.raw).to include(target.url)
      expect(report[:preserved_features][ids[0]]).to eq(["embeds"])
      expect(
        [
          Notification.count,
          PostAction.count,
          Jobs::UserEmail.jobs.size,
          Jobs::PostAlert.jobs.size,
        ],
      ).to eq(before_counts)
      expect(DiscordMigration::Importer.new(bundle).execute[:post_urls]).to eq(report[:post_urls])
    end
  end
end
