# frozen_string_literal: true
require "rails_helper"
require File.join(Rails.root, "script/import_scripts/base")
require_relative "compatibility"

RSpec.describe DiscordMigration::Compatibility do
  it "accepts this core for every importer" do
    expect {
      described_class.check!(described_class::TOPICS, described_class::TOPIC_SETTINGS)
    }.not_to raise_error
    expect {
      described_class.check!(described_class::CHAT, described_class::CHAT_SETTINGS)
    }.not_to raise_error
    expect { described_class.check!(described_class::CLAIM) }.not_to raise_error
  end

  it "refuses a core older than the minimum" do
    stub_const(Discourse::VERSION, "STRING", "2026.10.0-latest") do
      expect { described_class.check!([]) }.to raise_error(/older than the supported minimum/)
    end
  end

  it "names interfaces that are missing or changed shape" do
    interfaces = [
      ["Gone.thing", -> { PrettyText }, :no_such_method, 1],
      ["NoClass#x", "NoSuchCoreClass", :x, 0],
      ["PrettyText.cook with extra arguments", -> { PrettyText }, :cook, 4],
      [
        "DiscourseTagging with an unknown keyword",
        -> { DiscourseTagging },
        :tag_topic_by_names,
        3,
        [:nope],
      ],
      ["PrettyText.cook", -> { PrettyText }, :cook, 1],
    ]
    expect {
      described_class.check!(interfaces, %i[no_such_setting max_post_length])
    }.to raise_error(
      /Gone\.thing, NoClass#x, PrettyText\.cook with extra arguments, DiscourseTagging with an unknown keyword, site setting no_such_setting\z/,
    )
  end

  it "binds arguments the way Ruby does" do
    accepts = ->(params, positional, keywords = []) do
      described_class.accepts?(params, positional, keywords)
    end
    # def initialize(file, filename, opts = {}): keywords fill the optional hash
    upload_creator = [%i[req file], %i[req filename], %i[opt opts]]
    expect(accepts.(upload_creator, 2, [:type])).to eq(true)
    expect(accepts.(upload_creator, 3, [:type])).to eq(false)
    expect(accepts.(upload_creator, 1)).to eq(false)
    # def ensure_exist!(upload_ids: [], target: nil, ...)
    keywords = [%i[key upload_ids], %i[key target]]
    expect(accepts.(keywords, 0, [:upload_ids])).to eq(true)
    expect(accepts.(keywords, 0, [:other])).to eq(false)
    expect(accepts.([%i[keyreq needed]], 0, [])).to eq(false)
    expect(accepts.([%i[keyrest opts]], 0, [:anything])).to eq(true)
    expect(accepts.([%i[rest args]], 5)).to eq(true)
  end
end
