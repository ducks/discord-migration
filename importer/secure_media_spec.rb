# frozen_string_literal: true
require "rails_helper"
require "tmpdir"
require "fileutils"
require "socket"
require "net/http"
require "aws-sdk-s3"
require_relative "discourse"

RSpec.describe "Discord migration secure media" do
  it "stores real binary bytes privately and resumes without another upload" do
    WebMock.disable_net_connect!(allow_localhost: true)
    Dir.mktmpdir("discord-minio-") do |dir|
      socket = TCPServer.new("127.0.0.1", 0)
      port = socket.addr[1]
      socket.close
      endpoint = "http://127.0.0.1:#{port}"
      pid =
        Process.spawn(
          {
            "MINIO_ROOT_USER" => "migrationtest",
            "MINIO_ROOT_PASSWORD" => "local-fixture-password",
          },
          "/tmp/discord-migration-minio",
          "server",
          "#{dir}/data",
          "--address",
          "127.0.0.1:#{port}",
          "--console-address",
          "127.0.0.1:0",
          out: "#{dir}/server.log",
          err: %i[child out],
        )
      begin
        ready = false
        100.times do
          begin
            ready = Net::HTTP.get_response(URI("#{endpoint}/minio/health/ready")).code == "200"
          rescue Errno::ECONNREFUSED
            # Server is starting on a fresh local data directory.
          end
          break if ready
          sleep 0.1
        end
        raise "MinIO failed to start: #{File.read("#{dir}/server.log")}" unless ready
        SiteSetting.disable_emails = "yes"
        SiteSetting.authorized_extensions = "txt"
        SiteSetting.s3_endpoint = endpoint
        SiteSetting.s3_region = "us-east-1"
        SiteSetting.s3_access_key_id = "migrationtest"
        SiteSetting.s3_secret_access_key = "local-fixture-password"
        SiteSetting.s3_upload_bucket = "discord-migration-test"
        SiteSetting.enable_s3_uploads = true
        SiteSetting.secure_uploads = true
        client =
          Aws::S3::Client.new(
            endpoint: endpoint,
            region: "us-east-1",
            credentials: Aws::Credentials.new("migrationtest", "local-fixture-password"),
            force_path_style: true,
          )
        client.create_bucket(bucket: SiteSetting.s3_upload_bucket)
        bundle =
          DiscordMigration::Bundle.new(
            ENV.fetch("DISCORD_MIGRATION_TEST_BUNDLE", "/tmp/discord-migration-bundle"),
          )
        bundle.approval["target_id"] = Discourse.base_url
        before_jobs = [Jobs::UserEmail.jobs.size, Jobs::PostAlert.jobs.size]
        importer = DiscordMigration::Importer.new(bundle)
        original_checkpoint = importer.method(:checkpoint)
        importer.define_singleton_method(:checkpoint) do |kind, id, target|
          if kind == "upload"
            upload = Upload.find(target)
            key = Discourse.store.get_path_for_upload(upload)
            unless Net::HTTP.get_response(
                     URI("#{endpoint}/#{SiteSetting.s3_upload_bucket}/#{key}"),
                   ).code == "403"
              raise "new upload publicly readable before post"
            end
          end
          original_checkpoint.call(kind, id, target)
        end
        report = importer.execute
        expect([Jobs::UserEmail.jobs.size, Jobs::PostAlert.jobs.size]).to eq(before_jobs)
        post = Post.find(report[:posts].fetch("18446744073709551615"))
        upload = post.uploads.sole
        expect(upload.secure?).to eq(true)
        expect(upload.access_control_post_id).to eq(post.id)
        key = Discourse.store.get_path_for_upload(upload)
        bytes = client.get_object(bucket: SiteSetting.s3_upload_bucket, key: key).body.read
        expect(Digest::SHA256.hexdigest(bytes)).to eq(
          bundle.archive.fetch("attachments").values.first.fetch("status").fetch("sha256"),
        )
        expect(
          Net::HTTP.get_response(URI("#{endpoint}/#{SiteSetting.s3_upload_bucket}/#{key}")).code,
        ).to eq("403")
        count = Upload.count
        expect(DiscordMigration::Importer.new(bundle).execute[:posts]).to eq(report[:posts])
        expect(Upload.count).to eq(count)
        verified = DiscordMigration::Importer.new(bundle).verify
        expect(verified[:media].values.first.fetch("target_sha256")).to eq(
          Digest::SHA256.hexdigest(bytes),
        )
        # Exercise a real sanitizer transformation, rather than assuming image bytes survive unchanged.
        image_root = "#{dir}/image-bundle"
        FileUtils.cp_r(bundle.root, image_root)
        archive = JSON.parse(File.read("#{image_root}/archive.json"))
        archive["manifest"]["archive_id"] += "-image"
        svg =
          '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><script>alert(1)</script><rect width="16" height="16" fill="blue"/></svg>'
        attachment = archive.fetch("attachments").values.first
        attachment["filename"] = "fixture.svg"
        attachment["mime_type"] = "image/svg+xml"
        attachment["declared_bytes"] = svg.bytesize
        attachment["status"]["bytes"] = svg.bytesize
        attachment["status"]["sha256"] = Digest::SHA256.hexdigest(svg)
        File.write("#{image_root}/#{attachment.fetch("status").fetch("path")}", svg)
        archive_bytes = JSON.generate(archive)
        File.write("#{image_root}/archive.json", archive_bytes)
        plan = JSON.parse(File.read("#{image_root}/plan.json"))
        plan["archive_hash"] = Digest::SHA256.hexdigest(archive_bytes)
        plan["identities"] = report[:users].transform_values do |id|
          { "kind" => "existing", "target_user_id" => id }
        end
        plan_bytes = JSON.generate(plan)
        File.write("#{image_root}/plan.json", plan_bytes)
        approval = bundle.approval.merge("plan_hash" => Digest::SHA256.hexdigest(plan_bytes))
        File.write("#{image_root}/approval.json", JSON.generate(approval))
        SiteSetting.authorized_extensions = "txt|svg"
        image_bundle = DiscordMigration::Bundle.new(image_root)
        failing_importer = DiscordMigration::Importer.new(image_bundle)
        original_checkpoint = failing_importer.method(:checkpoint)
        failing_importer.define_singleton_method(:checkpoint) do |kind, id, target|
          raise "simulated upload checkpoint interruption" if kind == "upload"
          original_checkpoint.call(kind, id, target)
        end
        expect { failing_importer.execute }.to raise_error(/upload checkpoint interruption/)
        expect(
          PluginStore.get(
            image_bundle.namespace,
            "upload:#{archive.fetch("attachments").keys.first}",
          ),
        ).to be_nil
        image_report = DiscordMigration::Importer.new(image_bundle).execute
        expect { DiscordMigration::Bundle.new(image_root) }.not_to raise_error
        expect(File.read("#{image_root}/#{attachment.fetch("status").fetch("path")}")).to eq(svg)
        evidence = image_report[:media].values.first
        expect(evidence.fetch("source_sha256")).to eq(Digest::SHA256.hexdigest(svg))
        expect(evidence.fetch("target_sha256")).not_to eq(evidence.fetch("source_sha256"))
        expect(evidence.fetch("transformation")).to include("Discourse upload processing")
        expect(DiscordMigration::Importer.new(image_bundle).verify[:media]).to eq(
          image_report[:media],
        )
        client.put_object(
          bucket: SiteSetting.s3_upload_bucket,
          key: key,
          body: "corrupted target object",
        )
        expect { DiscordMigration::Importer.new(bundle).verify }.to raise_error(
          /target binary changed/,
        )
        client.put_object(
          bucket: SiteSetting.s3_upload_bucket,
          key: key,
          body: bytes,
          acl: "private",
        )
        expect(DiscordMigration::Importer.new(bundle).verify[:media]).to eq(verified[:media])
        if ENV["DISCORD_MIGRATION_REPLAY_BUNDLE"]
          replay = DiscordMigration::Bundle.new(ENV.fetch("DISCORD_MIGRATION_REPLAY_BUNDLE"))
          expect(replay.approval.fetch("target_id")).to eq(Discourse.base_url)
          replay_importer = DiscordMigration::Importer.new(replay)
          replay_report = replay_importer.execute
          source_ids = replay.archive.fetch("messages").keys.sort
          expect(replay_report[:posts].keys.sort).to eq(source_ids)
          expect(replay_report[:media]).not_to be_empty
          expect(DiscordMigration::Importer.new(replay).verify[:posts]).to eq(replay_report[:posts])
          counts = [User.count, Category.count, Post.count, Upload.count]
          expect(DiscordMigration::Importer.new(replay).execute[:posts]).to eq(
            replay_report[:posts],
          )
          expect([User.count, Category.count, Post.count, Upload.count]).to eq(counts)
        end
      ensure
        Process.kill("TERM", pid)
        Process.wait(pid)
      end
    end
  ensure
    WebMock.disable_net_connect!
  end
end
