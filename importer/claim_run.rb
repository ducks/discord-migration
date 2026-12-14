# frozen_string_literal: true
# Merge placeholders into members who signed up with Discord login. Dry run unless
# --apply. Schedule it (for example every few minutes) for a period after cutover.
require_relative "claim"
require "optparse"
apply = false
OptionParser.new { |parser| parser.on("--apply") { apply = true } }.parse!
puts JSON.pretty_generate(DiscordMigration::Claim.call(apply: apply))
