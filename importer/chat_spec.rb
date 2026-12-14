# frozen_string_literal: true
require "rails_helper"
require "fileutils"
require_relative "chat"
require_relative "test_store"

RSpec.describe DiscordMigration::ChatImporter do
  include DiscordMigrationTestStore
  let(:fixture) { ENV.fetch("DISCORD_MIGRATION_CHAT_BUNDLE") }
  let(:bundle) { DiscordMigration::Bundle.new("#{fixture}-text") }
  before do
    SearchIndexer.enable
    SiteSetting.chat_search_enabled = true
    SiteSetting.disable_emails = "yes"
    SiteSetting.chat_enabled = true
    SiteSetting.enable_public_channels = true
    SiteSetting.chat_channel_retention_days = 0
    bundle.approval["target_id"] = Discourse.base_url
  end

  after { SearchIndexer.disable }

  it "selects chat from the approved bundle and rejects a CLI override without writes" do
    require "stringio"
    Dir.mktmpdir("chat-runner-") do |root|
      FileUtils.cp_r("#{fixture}-text/.", root)
      approval = JSON.parse(File.read("#{root}/approval.json"))
      approval["target_id"] = Discourse.base_url
      File.write("#{root}/approval.json", JSON.generate(approval))
      previous_args, previous_stdout = ARGV.dup, $stdout
      counts = [Chat::Channel.count, Chat::Message.count, PluginStoreRow.count]
      begin
        capture = StringIO.new
        ARGV.replace(["--bundle", root])
        $stdout = capture
        load File.join(__dir__, "run.rb")
        report = JSON.parse(capture.string)
        expect(report.fetch("destination")).to eq("chat")
        expect(report.fetch("writes")).to eq(false)
        ARGV.replace(["--bundle", root, "--destination", "topics"])
        expect { load File.join(__dir__, "run.rb") }.to raise_error(/reviewed plan/)
      ensure
        ARGV.replace(previous_args)
        $stdout = previous_stdout
      end
      expect([Chat::Channel.count, Chat::Message.count, PluginStoreRow.count]).to eq(counts)
    end
  end

  it "imports historical channels, threads and identities silently and resumes" do
    before_notifications = Notification.count
    before_memberships = Chat::UserChatChannelMembership.count
    report = described_class.new(bundle).execute
    expect(report[:messages].size).to eq(4)
    expect(report[:channels].values.uniq.size).to eq(1)
    channel = Chat::Channel.find(report[:channels].fetch("10"))
    expect(channel.messages_count).to eq(4)
    expect(channel.name).to eq("fixture-10")
    expect(Guardian.new(Fabricate(:user)).can_see?(channel.chatable)).to eq(false)
    expect(Guardian.new(nil).can_see?(channel.chatable)).to eq(false)
    expect(Chat::UserChatChannelMembership.count).to eq(before_memberships)
    expect(Notification.count).to eq(before_notifications)
    report[:messages].each do |id, target|
      source = bundle.archive.fetch("messages").fetch(id)
      message = Chat::Message.find(target)
      expect(message.created_at).to eq(Time.iso8601(source.fetch("created_at")))
      expect(message.user_id).to eq(report[:users].fetch(source.fetch("author_id")))
      if source["reply_to"] && source.fetch("channel_id") == "10"
        expect(message.in_reply_to_id).to eq(report[:messages].fetch(source.fetch("reply_to")))
      end
      expect(message.cooked).to be_present
      expect(Chat::MessageSearchData.exists?(chat_message_id: target)).to eq(true)
      expect(message.thread.title).to eq("fixture-11") if source.fetch("channel_id") == "11"
    end
    counts = [Chat::Message.count, Chat::Channel.count, Chat::Thread.count, User.count]
    expect(described_class.new(bundle).execute[:messages]).to eq(report[:messages])
    expect(described_class.new(bundle).verify[:messages]).to eq(report[:messages])
    expect([Chat::Message.count, Chat::Channel.count, Chat::Thread.count, User.count]).to eq(counts)
    report[:users].each_value do |id|
      user = User.find(id)
      expect(user.staged && user.suspended? && !user.active).to eq(true)
    end
  end

  it "refuses retention, destination overrides and incompatible thread audiences before writes" do
    counts = [Chat::Message.count, Chat::Channel.count, User.count, PluginStoreRow.count]
    SiteSetting.chat_channel_retention_days = 90
    expect { described_class.new(bundle).execute }.to raise_error(/retention/)
    SiteSetting.chat_channel_retention_days = 0
    expect { DiscordMigration::Importer.new(bundle).execute }.to raise_error(/destination/)
    bundle.plan["categories"]["11"] = bundle.plan["categories"].fetch("11").merge(
      "target_key" => "private-thread",
    )
    expect { described_class.new(bundle).execute }.to raise_error(/reviewed audience/)
    expect([Chat::Message.count, Chat::Channel.count, User.count, PluginStoreRow.count]).to eq(
      counts,
    )
  end

  it "rolls back interrupted message creation and resumes without duplicates" do
    importer = described_class.new(bundle)
    original = importer.method(:checkpoint)
    importer.define_singleton_method(:checkpoint) do |kind, id, target|
      raise "interrupted message" if kind == "message"
      original.call(kind, id, target)
    end
    before = Chat::Message.count
    expect { importer.execute }.to raise_error(/interrupted message/)
    expect(Chat::Message.count).to eq(before)
    report = described_class.new(bundle).execute
    expect(report[:messages].size).to eq(4)
    message = Chat::Message.find(report[:messages].values.first)
    message.update_column(:message, "changed")
    expect { described_class.new(bundle).execute }.to raise_error(/chat message changed/)
  end

  it "supports existing authors, reviewed chunks, cross-thread links and empty channels" do
    existing = Fabricate(:user)
    source_id, source = bundle.archive.fetch("messages").first
    bundle.plan["identities"][source.fetch("author_id")] = {
      "kind" => "existing",
      "target_user_id" => existing.id,
    }
    body = source.fetch("content").fetch("value")
    bundle.plan["message_chunks"] = { source_id => [body[0...10], body[10..]] }
    thread_source =
      bundle.archive.fetch("messages").values.find { |m| m.fetch("channel_id") == "11" }
    thread_source["reply_to"] = source_id
    bundle.archive["messages"][thread_source.fetch("id")] = thread_source
    link =
      "\nhttps://discord.com/channels/#{bundle.archive.fetch("manifest").fetch("guild_id")}/11/#{thread_source.fetch("id")}"
    source["content"]["value"] = body + link
    bundle.archive["messages"][source_id] = source
    bundle.plan["message_chunks"][source_id] = [body, link]

    bundle.archive["channels"]["12"] = bundle
      .archive
      .fetch("channels")
      .fetch("10")
      .merge("id" => "12", "name" => "empty-channel")
    bundle.plan["categories"]["12"] = bundle.plan.fetch("categories").fetch("10").dup
    report = described_class.new(bundle).execute
    expect(report[:parts].size).to eq(5)
    expect(Chat::Message.find(report[:messages].fetch(source_id)).user_id).to eq(existing.id)
    expect(Chat::Channel.find(report[:channels].fetch("12")).messages_count).to eq(0)
    message = Chat::Message.find(report[:messages].fetch(thread_source.fetch("id")))
    expect(message.in_reply_to_id).to be_nil
    continuation = Chat::Message.find(report[:parts].fetch("#{source_id}:part:2"))
    expect(continuation.message).to include(message.url)
    expect(report[:message_urls].fetch(thread_source.fetch("id"))).to eq(message.url)

    expect(message.message).to include(Chat::Message.find(report[:messages].fetch(source_id)).url)
    expect(described_class.new(bundle).verify[:parts]).to eq(report[:parts])
    thread = message.thread
    thread.update_column(:title, "changed")
    expect { described_class.new(bundle).execute }.to raise_error(/thread changed/)
  end

  it "rechecks target accounting when an importer instance is reused" do
    importer = described_class.new(bundle)
    report = importer.execute
    importer.verify
    extra = Chat::Message.find(report[:messages].values.first).dup
    extra.message = "Unexpected target message after verification"
    extra.save!(validate: false)
    expect { importer.verify }.to raise_error(/unexpected target chat messages/)
  ensure
    importer&.close
  end

  it "resumes after interrupted thread creation and keeps preflight read-only" do
    importer = described_class.new(bundle)
    counts = [Chat::Channel.count, Chat::Message.count, PluginStoreRow.count]
    expect(importer.preflight[:writes]).to eq(false)
    expect([Chat::Channel.count, Chat::Message.count, PluginStoreRow.count]).to eq(counts)
    original = importer.method(:checkpoint)
    importer.define_singleton_method(:checkpoint) do |kind, id, target|
      raise "interrupted thread" if kind == "thread"
      original.call(kind, id, target)
    end
    expect { importer.execute }.to raise_error(/interrupted thread/)
    count = Chat::Message.count
    report = described_class.new(bundle).execute
    expect(Chat::Message.count).to eq(count)
    expect(described_class.new(bundle).verify[:messages]).to eq(report[:messages])
  end

  it "imports private uploads, verifies fetched bytes and detects changed references" do
    with_private_store do |client, endpoint|
      media_bundle = DiscordMigration::Bundle.new(fixture)
      media_bundle.approval["target_id"] = Discourse.base_url
      report = described_class.new(media_bundle).execute
      expect(report[:media].size).to eq(1)
      report[:media].each_value do |evidence|
        upload = Upload.find(evidence.fetch("upload_id"))
        expect(upload.secure?).to eq(true)
        expect(evidence.fetch("source_sha256")).to eq(evidence.fetch("target_sha256"))
        response =
          Net::HTTP.get_response(
            URI(
              "#{endpoint}/#{SiteSetting.s3_upload_bucket}/#{Discourse.store.get_path_for_upload(upload)}",
            ),
          )
        expect(response.code).to eq("403")
      end
      expect(described_class.new(media_bundle).verify[:messages]).to eq(report[:messages])
      expect(described_class.new(media_bundle).execute[:messages]).to eq(report[:messages])
      message = Chat::Message.joins(:upload_references).where(id: report[:messages].values).first!
      message.upload_references.delete_all
      expect { described_class.new(media_bundle).verify }.to raise_error(/uploads changed/)
    end
  end
end
