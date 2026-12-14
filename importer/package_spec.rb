# frozen_string_literal: true
require "rails_helper"
require_relative "discourse"
require_relative "test_store"

RSpec.describe "Packaged migration workflow" do
  include DiscordMigrationTestStore

  it "imports the packaged HTTP replay, verifies private media and resumes without duplicate writes" do
    with_private_store do |client, endpoint|
      bundle = DiscordMigration::Bundle.new(ENV.fetch("DISCORD_MIGRATION_PACKAGE_BUNDLE"))
      expect(bundle.approval.fetch("target_id")).to eq(Discourse.base_url)
      importer = DiscordMigration::Importer.new(bundle)
      started = Process.clock_gettime(Process::CLOCK_MONOTONIC)
      before = [
        Notification.count,
        WebHookEvent.count,
        Jobs::UserEmail.jobs.size,
        Jobs::PostAlert.jobs.size,
      ]
      expect(importer.preflight[:writes]).to eq(false)
      report = importer.execute
      included = bundle.archive.fetch("messages").keys - bundle.plan.fetch("exclusions").keys
      expect(report[:posts].keys.sort).to eq(included.sort)
      expect(included.size).to eq(ENV.fetch("DISCORD_MIGRATION_EXPECTED_MESSAGES", "248").to_i)
      expect(
        [
          Notification.count,
          WebHookEvent.count,
          Jobs::UserEmail.jobs.size,
          Jobs::PostAlert.jobs.size,
        ],
      ).to eq(before)
      report[:users].each_value do |id|
        user = User.find(id)
        expect(user.staged).to eq(true)
        expect(user.active).to eq(false)
        expect(user.suspended?).to eq(true)
      end
      outsider = Fabricate(:user)
      report[:categories].each_value do |id|
        expect(Guardian.new(outsider).can_see?(Category.find(id))).to eq(false)
        expect(Guardian.new(nil).can_see?(Category.find(id))).to eq(false)
      end
      report[:media].each do |source_id, evidence|
        upload = Upload.find(evidence.fetch("upload_id"))
        key = Discourse.store.get_path_for_upload(upload)
        expect(upload.secure?).to eq(true)
        expect(
          Net::HTTP.get_response(URI("#{endpoint}/#{SiteSetting.s3_upload_bucket}/#{key}")).code,
        ).to eq("403")
        bytes = client.get_object(bucket: SiteSetting.s3_upload_bucket, key: key).body.read
        expected =
          bundle.archive.fetch("attachments").fetch(source_id).fetch("status").fetch("sha256")
        expect(Digest::SHA256.hexdigest(bytes)).to eq(expected)
      end
      expect(report[:media]).not_to be_empty
      counts = [User.count, Category.count, Topic.count, Post.count, Upload.count]
      expect(DiscordMigration::Importer.new(bundle).execute[:posts]).to eq(report[:posts])
      expect(DiscordMigration::Importer.new(bundle).verify[:posts]).to eq(report[:posts])
      expect([User.count, Category.count, Topic.count, Post.count, Upload.count]).to eq(counts)
      if (path = ENV["DISCORD_MIGRATION_PACKAGE_REPORT"])
        File.write(
          path,
          JSON.pretty_generate(
            {
              posts: included.size,
              media: report[:media].size,
              private: true,
              resumed: true,
              verified: true,
              elapsed_seconds: Process.clock_gettime(Process::CLOCK_MONOTONIC) - started,
              peak_rss_kib: File.read("/proc/self/status")[/VmHWM:\s+(\d+)/, 1].to_i,
            },
          ),
        )
      end
    end
  end
end
