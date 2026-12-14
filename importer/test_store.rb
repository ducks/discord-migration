# frozen_string_literal: true
require "tmpdir"
require "socket"
require "net/http"
require "aws-sdk-s3"

module DiscordMigrationTestStore
  def with_private_store
    WebMock.disable_net_connect!(allow_localhost: true)
    Dir.mktmpdir("discord-package-minio-") do |directory|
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
          "#{directory}/data",
          "--address",
          "127.0.0.1:#{port}",
          "--console-address",
          "127.0.0.1:0",
          out: "#{directory}/server.log",
          err: %i[child out],
        )
      begin
        ready = false
        100.times do
          begin
            ready = Net::HTTP.get_response(URI("#{endpoint}/minio/health/ready")).code == "200"
          rescue Errno::ECONNREFUSED
          end
          break if ready
          sleep 0.1
        end
        raise "MinIO did not start" unless ready
        SiteSetting.disable_emails = "yes"
        SiteSetting.authorized_extensions = "txt"
        SiteSetting.s3_endpoint = endpoint
        SiteSetting.s3_region = "us-east-1"
        SiteSetting.s3_access_key_id = "migrationtest"
        SiteSetting.s3_secret_access_key = "local-fixture-password"
        SiteSetting.s3_upload_bucket = "discord-package-test"
        SiteSetting.enable_s3_uploads = true
        SiteSetting.secure_uploads = true
        client =
          Aws::S3::Client.new(
            endpoint: endpoint,
            region: "us-east-1",
            force_path_style: true,
            credentials: Aws::Credentials.new("migrationtest", "local-fixture-password"),
          )
        client.create_bucket(bucket: SiteSetting.s3_upload_bucket)
        yield client, endpoint
      ensure
        Process.kill("TERM", pid)
        Process.wait(pid)
      end
    end
  end
end
