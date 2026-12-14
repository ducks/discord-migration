# frozen_string_literal: true
module DiscordMigration
  module Fidelity
    module_function

    def text(body, guild_id:, posts:, users:)
      fence = nil
      body
        .lines
        .map do |line|
          delimiter = line.match(/\A {0,3}(`{3,}|~{3,})/)
          if fence
            fence = nil if delimiter && delimiter[1][0] == fence[0] &&
              delimiter[1].size >= fence.size
            next line
          end
          if delimiter
            fence = delimiter[1]
            next line
          end
          # Preserve indented code and lines containing inline code conservatively.
          next line if line.match?(/\A(?: {4}|\t)/) || line.include?("`")
          result =
            line.gsub(
              %r{https://(?:www\.)?(?:discord\.com|discordapp\.com)/channels/(\d+)/(\d+)/(\d+)},
            ) do |link|
              match = Regexp.last_match
              if match[1] == guild_id && (post = posts[match[3]])
                post.url
              else
                link
              end
            end
          result =
            result.gsub(/<@!?(\d+)>/) do |mention|
              user = users[Regexp.last_match(1)]
              user ? "@#{user.username}" : "[Discord user #{Regexp.last_match(1)}]"
            end
          result = result.gsub(/<@&(\d+)>/, '[Discord role \\1]')
          result = result.gsub(/<#(\d+)>/, '[Discord channel \\1]')
          result = result.gsub(/<a?:([A-Za-z0-9_]+):(\d+)>/, '[Discord emoji \\1 (\\2)]')
          result.gsub(/\|\|(.+?)\|\|/, '[spoiler]\\1[/spoiler]')
        end
        .join
    end

    # at: the rendered post's [topic_id, post_number], when it has one. A reply to an
    # earlier post in the same topic is shown by Discourse's native reply link, so it
    # needs no text. reply_author: the replied-to author's target user, when mapped.
    def render(base, source, guild_id:, posts:, users:, raw_source: {}, at: nil, reply_author: nil)
      result = text(base, guild_id: guild_id, posts: posts, users: users)
      if (reply = source["reply_to"])
        if (post = posts[reply])
          native =
            at && post.respond_to?(:topic_id) && post.topic_id == at[0] && post.post_number < at[1]
          unless native
            who = reply_author ? " @#{reply_author.username}" : ""
            result += "\n\n[In reply to#{who}](#{post.url})"
          end
        else
          result += "\n\n_In reply to a Discord message that was not imported (#{reply})_"
        end
      end
      features = {}
      features["embeds"] = source["embeds"] unless source.fetch("embeds", []).empty?
      %w[reactions poll sticker_items components].each do |key|
        value = raw_source[key]
        features[key] = value if value && value != [] && value != {}
      end
      features["message_type"] = source["source_type"] unless [0, 19].include?(
        source["source_type"],
      )
      unless features.empty?
        json = JSON.pretty_generate(features)
        fence = "`" * [3, json.scan(/`+/).map(&:size).max.to_i + 1].max
        result +=
          "\n\nDiscord metadata (preserved data, not native Discourse interactions):\n\n#{fence}json\n#{json}\n#{fence}"
      end
      [result, features.keys]
    end
  end
end
