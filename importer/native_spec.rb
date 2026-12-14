# frozen_string_literal: true
require "rails_helper"
require_relative "native"
require_relative "test_store"

RSpec.describe DiscordMigration::NativeImporter do
  include DiscordMigrationTestStore

  before do
    DiscordMigration::NativeRuntime.load!(
      ENV.fetch("DISCORD_NATIVE_RUNTIME"),
      sqlite_lib: ENV.fetch("DISCORD_NATIVE_SQLITE_LIB"),
    )
  end

  def open_bundle
    DiscordMigration::NativeBundle.new(ENV.fetch("DISCORD_NATIVE_PREPARED"))
  end

  it "loads native bodies and embedded files privately, resolves actual native placeholders and resumes" do
    with_private_store do |client, endpoint|
      bundle = open_bundle
      begin
        bundle
          .plan
          .fetch("identities")
          .each_value do |identity|
            if identity.fetch("kind") == "existing" &&
                 !User.exists?(identity.fetch("target_user_id"))
              Fabricate(:user, id: identity.fetch("target_user_id"))
            end
          end
        expect(bundle.approval.fetch("target_id")).to eq(Discourse.base_url)
        importer = described_class.new(bundle)
        original_checkpoint = importer.method(:checkpoint)
        importer.define_singleton_method(:checkpoint) do |kind, id, target|
          if kind == "upload"
            upload = Upload.find(target)
            key = Discourse.store.get_path_for_upload(upload)
            unless Net::HTTP.get_response(
                     URI("#{endpoint}/#{SiteSetting.s3_upload_bucket}/#{key}"),
                   ).code == "403"
              raise "native upload was public before its post"
            end
          end
          original_checkpoint.call(kind, id, target)
        end
        before = [
          Notification.count,
          WebHookEvent.count,
          Jobs::UserEmail.jobs.size,
          Jobs::PostAlert.jobs.size,
        ]
        expect(importer.preflight[:writes]).to eq(false)
        report = importer.execute
        expect(report[:parts].values.flat_map(&:to_a).size).to eq(
          bundle.native_manifest.fetch("counts").fetch("posts"),
        )
        expect(report[:posts].size).to eq(
          bundle.plan.fetch("topics").sum { |topic| topic.fetch("message_ids").size },
        )
        expect(
          [
            Notification.count,
            WebHookEvent.count,
            Jobs::UserEmail.jobs.size,
            Jobs::PostAlert.jobs.size,
          ],
        ).to eq(before)
        report[:users].each do |source, id|
          user = User.find(id)
          if bundle.plan.fetch("identities").fetch(source).fetch("kind") == "existing"
            expect(user.id).to eq(
              bundle.plan.fetch("identities").fetch(source).fetch("target_user_id"),
            )
          else
            expect(user.staged).to eq(true)
            expect(user.active).to eq(false)
            expect(user.suspended?).to eq(true)
            expect(user.admin).to eq(false)
          end
        end
        report[:categories].each_value do |id|
          category = Category.find(id)
          expect(category.category_groups.pluck(:group_id)).to eq([Group::AUTO_GROUPS[:staff]])
          expect(Guardian.new(nil).can_see?(category)).to eq(false)
        end
        posts = Post.where(id: report[:parts].values.flat_map(&:to_a)).to_a
        expect(posts.any? { |post| post.raw.include?("\u{E000}") }).to eq(false)
        expect(posts.map(&:raw).join).to include("upload://")
        if bundle.native_manifest.fetch("counts").fetch("embed_links") > 0
          expect(posts.map(&:raw).join).to include("#{Discourse.base_url}/t/")
        end
        report[:media].each do |source, evidence|
          upload = Upload.find(evidence.fetch("upload_id"))
          expect(upload.secure?).to eq(true)
          key = Discourse.store.get_path_for_upload(upload)
          expect(
            Net::HTTP.get_response(URI("#{endpoint}/#{SiteSetting.s3_upload_bucket}/#{key}")).code,
          ).to eq("403")
          bytes = client.get_object(bucket: SiteSetting.s3_upload_bucket, key: key).body.read
          expect(Digest::SHA256.hexdigest(bytes)).to eq(
            bundle.archive.fetch("attachments").fetch(source).fetch("status").fetch("sha256"),
          )
        end
        counts = [User.count, Category.count, Topic.count, Post.count, Upload.count]
        expect(described_class.new(bundle).execute[:posts]).to eq(report[:posts])
        expect(described_class.new(bundle).verify[:posts]).to eq(report[:posts])
        expect(described_class.new(bundle).verify(approved_audience: true)[:audience_mode]).to eq(
          "approved",
        )
        expect([User.count, Category.count, Topic.count, Post.count, Upload.count]).to eq(counts)
        report[:categories].each_value do |id|
          category = Category.find(id)
          category.set_permissions("everyone" => CategoryGroup.permission_types[:readonly])
          category.save!
        end
        expect { described_class.new(bundle).verify }.to raise_error(/visibility changed/)
      ensure
        bundle.close
      end
    end
  end

  it "rolls back an interrupted native post and resumes without duplicates" do
    with_private_store do
      bundle = open_bundle
      begin
        bundle
          .plan
          .fetch("identities")
          .each_value do |identity|
            if identity.fetch("kind") == "existing" &&
                 !User.exists?(identity.fetch("target_user_id"))
              Fabricate(:user, id: identity.fetch("target_user_id"))
            end
          end
        importer = described_class.new(bundle)
        original = importer.method(:checkpoint)
        failed = false
        importer.define_singleton_method(:checkpoint) do |kind, id, target|
          if kind == "post" && !failed
            failed = true
            raise "native test interruption"
          end
          original.call(kind, id, target)
        end
        expect { importer.execute }.to raise_error(/native test interruption/)
        report = described_class.new(bundle).execute
        expect(report[:parts].values.flat_map(&:to_a).uniq.size).to eq(
          bundle.native_manifest.fetch("counts").fetch("posts"),
        )
        expect(described_class.new(bundle).verify[:posts]).to eq(report[:posts])
      ensure
        bundle.close
      end
    end
  end

  it "rejects prepared input corruption before target writes" do
    before = [User.count, Category.count, Post.count, Upload.count]
    Dir.mktmpdir("native-corruption-") do |directory|
      FileUtils.cp_r("#{ENV.fetch("DISCORD_NATIVE_PREPARED")}/.", directory)
      File.open(File.join(directory, "native/intermediate.db"), "ab") do |file|
        file.write("changed")
      end
      expect { DiscordMigration::NativeBundle.new(directory) }.to raise_error(
        /prepared input changed/,
      )
      expect([User.count, Category.count, Post.count, Upload.count]).to eq(before)
    end
  end

  it "runs the native command in read-only preflight mode and emits JSON" do
    require "stringio"
    with_private_store do
      bundle = open_bundle
      begin
        bundle
          .plan
          .fetch("identities")
          .each_value do |identity|
            if identity.fetch("kind") == "existing" &&
                 !User.exists?(identity.fetch("target_user_id"))
              Fabricate(:user, id: identity.fetch("target_user_id"))
            end
          end
      ensure
        bundle.close
      end
      before = [User.count, Category.count, Post.count, Upload.count]
      arguments, output = ARGV.dup, $stdout
      capture = StringIO.new
      begin
        ARGV.replace(
          [
            "--prepared",
            ENV.fetch("DISCORD_NATIVE_PREPARED"),
            "--runtime",
            ENV.fetch("DISCORD_NATIVE_RUNTIME"),
            "--sqlite-lib",
            ENV.fetch("DISCORD_NATIVE_SQLITE_LIB"),
          ],
        )
        $stdout = capture
        load File.join(__dir__, "native_run.rb")
      ensure
        ARGV.replace(arguments)
        $stdout = output
      end
      expect(JSON.parse(capture.string).fetch("writes")).to eq(false)
      expect([User.count, Category.count, Post.count, Upload.count]).to eq(before)
    end
  end

  it "rejects wrong targets, missing existing accounts and enabled notifications before writes" do
    with_private_store do
      bundle = open_bundle
      begin
        before = [User.count, Category.count, Post.count, Upload.count]
        bundle.approval["target_id"] = "https://wrong.invalid"
        expect { described_class.new(bundle).preflight }.to raise_error(/another target/)
        bundle.approval["target_id"] = Discourse.base_url
        SiteSetting.disable_emails = "no"
        expect { described_class.new(bundle).preflight }.to raise_error(/outbound email/)
        SiteSetting.disable_emails = "yes"
        bundle
          .plan
          .fetch("identities")
          .values
          .first
          .replace({ "kind" => "existing", "target_user_id" => 9_999_999 })
        expect { described_class.new(bundle).preflight }.to raise_error(/target user missing/)
        expect([User.count, Category.count, Post.count, Upload.count]).to eq(before)
      ensure
        bundle.close
      end
    end
  end
end
