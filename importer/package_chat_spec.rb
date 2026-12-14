# frozen_string_literal: true
require "rails_helper"
require_relative "chat"
require_relative "test_store"

RSpec.describe "Packaged chat workflow" do
  include DiscordMigrationTestStore

  it "imports the packaged HTTP replay into private chat and verifies retry" do
    SiteSetting.chat_enabled = true
    SiteSetting.enable_public_channels = true
    SiteSetting.chat_channel_retention_days = 0
    with_private_store do |client, endpoint|
      bundle = DiscordMigration::Bundle.new(ENV.fetch("DISCORD_MIGRATION_PACKAGE_CHAT_BUNDLE"))
      importer = DiscordMigration::ChatImporter.new(bundle)
      begin
        expect(bundle.approval.fetch("target_id")).to eq(Discourse.base_url)
        expect(bundle.plan.fetch("destination")).to eq("chat")
        before = [Notification.count, Chat::UserChatChannelMembership.count, WebHookEvent.count]
        expect(importer.preflight[:writes]).to eq(false)
        report = importer.execute
        included = bundle.archive.fetch("messages").keys - bundle.plan.fetch("exclusions").keys
        expect(report[:messages].keys.sort).to eq(included.sort)
        expect(
          [Notification.count, Chat::UserChatChannelMembership.count, WebHookEvent.count],
        ).to eq(before)
        report[:messages].each do |id, target|
          source = bundle.archive.fetch("messages").fetch(id)
          message = Chat::Message.find(target)
          expect(message.created_at).to eq(Time.iso8601(source.fetch("created_at")))
          expect(message.user_id).to eq(report[:users].fetch(source.fetch("author_id")))
          expect(message.cooked).to be_present
        end
        outsider = Fabricate(:user)
        report[:channels].each_value do |id|
          category = Chat::Channel.find(id).chatable
          expect(Guardian.new(outsider).can_see?(category)).to eq(false)
          expect(Guardian.new(nil).can_see?(category)).to eq(false)
        end
        expect(report[:media]).not_to be_empty
        report[:media].each do |source_id, evidence|
          upload = Upload.find(evidence.fetch("upload_id"))
          expect(upload.secure?).to eq(true)
          key = Discourse.store.get_path_for_upload(upload)
          expect(
            Net::HTTP.get_response(URI("#{endpoint}/#{SiteSetting.s3_upload_bucket}/#{key}")).code,
          ).to eq("403")
          bytes = client.get_object(bucket: SiteSetting.s3_upload_bucket, key: key).body.read
          expected =
            bundle.archive.fetch("attachments").fetch(source_id).fetch("status").fetch("sha256")
          expect(Digest::SHA256.hexdigest(bytes)).to eq(expected)
        end
        counts = [
          Chat::Message.count,
          Chat::Channel.count,
          Chat::Thread.count,
          User.count,
          Upload.count,
        ]
        original = report[:messages].to_h
        expect(importer.verify[:messages].to_h).to eq(original)
        expect(importer.execute[:messages].to_h).to eq(original)
        expect(
          [Chat::Message.count, Chat::Channel.count, Chat::Thread.count, User.count, Upload.count],
        ).to eq(counts)
        File.write(
          ENV.fetch("DISCORD_MIGRATION_PACKAGE_CHAT_REPORT"),
          JSON.pretty_generate(
            { messages: included.size, private: true, verified: true, resumed: true },
          ),
        )
      ensure
        importer.close
        bundle.close
      end
    end
  end
end
