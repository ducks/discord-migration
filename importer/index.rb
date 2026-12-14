# frozen_string_literal: true
require "json"
require "digest"
require "tmpdir"
require "tempfile"
require "fileutils"
require "stringio"

module DiscordMigration
  module SqliteBudget
    def self.settings(environment = ENV)
      values =
        [["CACHE", 8], ["SOFT_LIMIT", 16], ["HARD_LIMIT", 64]].map do |name, default|
          key = "DISCORD_MIGRATION_SQLITE_#{name}_MIB"
          value = environment.fetch(key, default.to_s)
          unless value.match?(/\A[0-9]+\z/) && value.length <= 20 &&
                   (1..2_097_151).cover?(value.to_i)
            raise "#{key} must be an integer between 1 and 2097151 MiB"
          end
          value.to_i
        end
      cache, soft, hard = values
      unless cache <= soft && soft <= hard
        raise "SQLite budgets require CACHE <= SOFT_LIMIT <= HARD_LIMIT"
      end
      values
    end

    def self.pragmas
      cache, soft, hard = settings
      [
        "PRAGMA cache_size=-#{cache * 1024}",
        "PRAGMA temp_store=FILE",
        "PRAGMA mmap_size=0",
        "PRAGMA soft_heap_limit=#{soft * 1024 * 1024}",
        "PRAGMA hard_heap_limit=#{hard * 1024 * 1024}",
      ]
    end
  end
  # A record is bounded before JSON.parse allocates its object graph.
  class JsonReader
    MAX_RECORD = 1024 * 1024
    class UniqueHash < Hash
      def []=(key, value)
        raise "duplicate JSON key" if key?(key)
        super
      end
    end

    def initialize(path)
      @file = File.open(path, "rb")
      @digest = Digest::SHA256.new
      @buffer = "".b
      @position = 0
    end

    def byte
      return nil if @eof
      if @position == @buffer.bytesize
        @buffer = @file.read(16_384)
        @position = 0
        unless @buffer
          @eof = true
          return nil
        end
        @digest.update(@buffer)
      end
      @buffer.getbyte(@position)
    end

    def peek
      while (value = byte) && [9, 10, 13, 32].include?(value)
        @position += 1
      end
      value
    end

    def take(expected)
      raise "invalid JSON delimiter" unless peek == expected.ord
      @position += 1
    end

    def value
      raise "missing JSON value" unless peek
      text = "".b
      nesting = 0
      quoted = false
      escaped = false
      first = true
      while (current = byte)
        if !first && !quoted && nesting.zero? && [9, 10, 13, 32, 44, 58, 93, 125].include?(current)
          break
        end
        text << current
        @position += 1
        raise "JSON record exceeds 1 MiB" if text.bytesize > MAX_RECORD
        if quoted
          if escaped
            escaped = false
          elsif current == 92
            escaped = true
          elsif current == 34
            quoted = false
            break if nesting.zero?
          end
        elsif current == 34
          quoted = true
        elsif current == 91 || current == 123
          nesting += 1
        elsif current == 93 || current == 125
          nesting -= 1
          break if nesting.zero?
        end
        first = false
      end
      plain(JSON.parse(text.force_encoding(Encoding::UTF_8), object_class: UniqueHash))
    end

    def plain(value)
      case value
      when Hash
        value.to_h.transform_values { |item| plain(item) }
      when Array
        value.map { |item| plain(item) }
      else
        value
      end
    end

    def object
      take("{")
      return take("}") if peek == 125
      loop do
        key = value
        raise "non-string JSON key" unless key.is_a?(String)
        take(":")
        yield key
        break take("}") if peek == 125
        take(",")
      end
    end

    def array
      take("[")
      return take("]") if peek == 93
      position = 0
      loop do
        yield position
        position += 1
        break take("]") if peek == 93
        take(",")
      end
    end

    def finish
      raise "trailing JSON data" if peek
      @digest.hexdigest
    end

    def self.small(path)
      reader = new(path)
      value = reader.value
      reader.finish
      value
    ensure
      reader&.close
    end

    def close = @file.close
  end

  module JsonStream
    def self.write(value, output)
      case value
      when Hash, IndexedMap, MapView
        output.write("{")
        first = true
        value.each do |key, item|
          output.write(",") unless first
          first = false
          output.write(JSON.generate(key.to_s))
          output.write(":")
          write(item, output)
        end
        output.write("}")
      when Array, IndexedArray
        output.write("[")
        first = true
        value.each do |item|
          output.write(",") unless first
          first = false
          write(item, output)
        end
        output.write("]")
      else
        output.write(JSON.generate(value))
      end
    end

    class RecordOutput < StringIO
      def write(value)
        if size + value.bytesize > JsonReader::MAX_RECORD
          raise "JSON record exceeds 1 MiB; stream this collection"
        end
        super
      end
    end

    def to_json(*)
      output = RecordOutput.new
      JsonStream.write(self, output)
      output.string
    end
  end

  module MapMethods
    include Enumerable
    include JsonStream
    def each_key
      return enum_for(:each_key) unless block_given?
      each { |key, _| yield key }
    end
    def each_value
      return enum_for(:each_value) unless block_given?
      each { |_, value| yield value }
    end
    def keys = each_key.to_a
    def values = each_value.to_a
    def empty? = size.zero?
    def [](key) = fetch(key, nil)
    def key?(key) = fetch(key) { return false }.then { true }
    def transform_values(&block) = MapView.new(self, &block)
    def ==(other)
      other.respond_to?(:fetch) && other.size == size &&
        all? { |key, value| other.key?(key) && value == other.fetch(key) }
    end
  end

  class MapView
    include MapMethods
    def initialize(source, &transform)
      @source, @transform = source, transform
    end
    def size = @source.size
    def fetch(key, *default, &block)
      value =
        @source.fetch(key) do
          return block ? block.call(key) : default.fetch(0) { raise KeyError, key }
        end
      @transform.call(value)
    end
    def each
      return enum_for(:each) unless block_given?
      @source.each { |key, value| yield key, @transform.call(value) }
    end
  end

  class IndexedMap
    include MapMethods
    attr_reader :index, :kind
    def initialize(index, kind)
      @index, @kind = index, kind
    end
    def size = index.query("SELECT count(*) FROM records WHERE kind=?", kind).first.first
    def fetch(key, *default)
      row = index.query("SELECT value FROM records WHERE kind=? AND key=?", kind, key&.to_s).first
      return decode(key, row.first) if row
      return yield(key) if block_given?
      return default.first unless default.empty?
      raise KeyError, "missing indexed key #{key}"
    end
    def decode(_key, raw) = JSON.parse(raw)
    def []=(key, value)
      index.query(
        "INSERT INTO records VALUES(?,?,?) ON CONFLICT(kind,key) DO UPDATE SET value=excluded.value",
        kind,
        key.to_s,
        JSON.generate(value),
      )
      value
    end
    def insert(key, value)
      index.query("INSERT INTO records VALUES(?,?,?)", kind, key.to_s, JSON.generate(value))
    end
    def each
      return enum_for(:each) unless block_given?
      after = ""
      comparison = ">="
      loop do
        rows =
          index.query(
            "SELECT key,value FROM records WHERE kind=? AND key #{comparison} ? ORDER BY key LIMIT 16",
            kind,
            after,
          )
        break if rows.empty?
        rows.each { |key, raw| yield key, decode(key, raw) }
        after = rows.last.first
        comparison = ">"
      end
    end
    def any_key_prefix?(prefix)
      row =
        index.query(
          "SELECT key FROM records WHERE kind=? AND key>=? ORDER BY key LIMIT 1",
          kind,
          prefix,
        ).first
      row && row.first.start_with?(prefix)
    end
  end

  class IndexedArray
    include Enumerable
    include JsonStream
    attr_reader :index, :kind
    def initialize(index, kind)
      @index, @kind = index, kind
    end
    def size = index.query("SELECT count(*) FROM items WHERE kind=?", kind).first.first
    alias length size
    def empty? = size.zero?
    def decode(_position, raw) = JSON.parse(raw)
    def fetch(position)
      position += size if position.negative?
      row = index.query("SELECT value FROM items WHERE kind=? AND position=?", kind, position).first
      raise IndexError, position.to_s unless row
      decode(position, row.first)
    end
    def [](position) = fetch(position)
    def first = empty? ? nil : fetch(0)
    def last = empty? ? nil : fetch(-1)
    def each_index
      return enum_for(:each_index) unless block_given?
      size.times { |i| yield i }
    end
    def each
      return enum_for(:each) unless block_given?
      after = -1
      loop do
        rows =
          index.query(
            "SELECT position,value FROM items WHERE kind=? AND position>? ORDER BY position LIMIT 16",
            kind,
            after,
          )
        break if rows.empty?
        rows.each { |position, raw| yield decode(position, raw) }
        after = rows.last.first
      end
    end
    def ==(other) =
      other.respond_to?(:size) && size == other.size &&
        each_with_index.all? { |value, i| value == other[i] }
  end

  class IndexedTopics < IndexedArray
    def decode(position, raw)
      JSON.parse(raw).merge("message_ids" => IndexedArray.new(index, "topic:#{position}"))
    end
  end
  class IndexedChunks < IndexedMap
    def decode(key, _raw) = IndexedArray.new(index, "chunks:#{key}")
  end

  class RecordIndex
    ARCHIVE_FIELDS = %w[manifest channels authors messages attachments raw_pages checkpoints].freeze
    PLAN_FIELDS = %w[
      schema_version
      plan_id
      revision
      archive_hash
      grouping_version
      destination
      categories
      identities
      topics
      exclusions
      unresolved
      reviewer_edits
      assignment_reasons
      acknowledgements
      target_limits
      message_chunks
      approval
    ].freeze
    MANIFEST_FIELDS = %w[
      schema_version
      archive_id
      guild_id
      exporter_version
      started_at
      completed_at
      cutoff
      scope
      access_observations
    ].freeze

    def initialize
      library = ENV["DISCORD_MIGRATION_SQLITE_LIB"]
      $LOAD_PATH.unshift(library) if library && !$LOAD_PATH.include?(library)
      require "sqlite3"
      budget = SqliteBudget.pragmas
      @temporary = Tempfile.new(%w[discord-index- .sqlite])
      @db = SQLite3::Database.new(@temporary.path)
      [
        "PRAGMA synchronous=OFF",
        *budget,
        "CREATE TABLE records(kind TEXT NOT NULL,key TEXT NOT NULL,value TEXT NOT NULL,PRIMARY KEY(kind,key))",
        "CREATE TABLE items(kind TEXT NOT NULL,position INTEGER NOT NULL,value TEXT NOT NULL,PRIMARY KEY(kind,position))",
        "CREATE TABLE target_keys(kind TEXT NOT NULL,source TEXT NOT NULL,target INTEGER,PRIMARY KEY(kind,source))",
        "CREATE INDEX target_keys_lookup ON target_keys(kind,target)",
      ].each { |sql| query(sql) }
    rescue Exception
      close
      raise
    end

    def query(sql, *arguments)
      @db.execute(sql, arguments)
    end
    def map(kind) = IndexedMap.new(self, kind)
    def array(kind) = IndexedArray.new(self, kind)
    def add(kind, position, value)
      query("INSERT INTO items VALUES(?,?,?)", kind, position, JSON.generate(value))
    end
    def read_map(reader, kind)
      result = map(kind)
      reader.object { |key| result.insert(key, reader.value) }
      result
    end
    def read_array(reader, kind)
      reader.array { |position| add(kind, position, reader.value) }
      array(kind)
    end
    def fields(reader, allowed)
      result = {}
      reader.object do |key|
        unless allowed.include?(key) && !result.key?(key)
          raise "duplicate or unknown document field"
        end
        result[key] = yield key
      end
      result
    end
    def document(path, name)
      reader = JsonReader.new(path)
      query("BEGIN")
      result =
        fields(reader, name == "archive" ? ARCHIVE_FIELDS : PLAN_FIELDS) do |key|
          kind = "#{name}.#{key}"
          if key == "manifest"
            fields(reader, MANIFEST_FIELDS) do |field|
              case field
              when "scope"
                read_map(reader, "scope")
              when "access_observations"
                read_array(reader, "observations")
              else
                reader.value
              end
            end
          elsif key == "topics"
            reader.array do |position|
              topic =
                fields(reader, %w[id channel_id title title_origin message_ids]) do |field|
                  field == "message_ids" ? read_array(reader, "topic:#{position}") : reader.value
                end
              topic.delete("message_ids")
              add(kind, position, topic)
            end
            IndexedTopics.new(self, kind)
          elsif key == "message_chunks"
            reader.object do |id|
              map(kind).insert(id, true)
              read_array(reader, "chunks:#{id}")
            end
            IndexedChunks.new(self, kind)
          elsif %w[
                channels
                authors
                messages
                attachments
                raw_pages
                checkpoints
                categories
                identities
                exclusions
                assignment_reasons
                acknowledgements
              ].include?(key)
            read_map(reader, kind)
          elsif %w[unresolved reviewer_edits].include?(key)
            read_array(reader, kind)
          else
            reader.value
          end
        end
      digest = reader.finish
      query("COMMIT")
      [result, digest]
    rescue Exception
      query("ROLLBACK") if reader
      raise
    ensure
      reader&.close
    end

    def mapped_document(path, name, allowed, maps)
      reader = JsonReader.new(path)
      query("BEGIN")
      result =
        fields(reader, allowed) do |key|
          maps.include?(key) ? read_map(reader, "#{name}.#{key}") : reader.value
        end
      reader.finish
      query("COMMIT")
      result
    rescue Exception
      query("ROLLBACK") if reader
      raise
    ensure
      reader&.close
    end

    def self.each_file(root, &block)
      Dir.each_child(root) do |name|
        path = File.join(root, name)
        raise "symlink in prepared input" if File.symlink?(path)
        if File.directory?(path)
          each_file(path, &block)
        elsif File.file?(path)
          yield path
        else
          raise "non-regular prepared input"
        end
      end
    end

    def close
      @db&.close
      @db = nil
      @temporary&.close!
      @temporary = nil
    end
  end
end

module DiscordMigration
  class ModelMap < IndexedMap
    def initialize(index, kind, model)
      super(index, kind)
      @model = model
    end
    def decode(_key, raw)
      id = JSON.parse(raw)
      @model.find(id) if id
    end
    def []=(key, value)
      index.query(
        "INSERT INTO target_keys VALUES(?,?,?) ON CONFLICT(kind,source) DO UPDATE SET target=excluded.target",
        kind,
        key.to_s,
        value&.id,
      )
      super(key, value&.id)
    end
    def source_for(id) =
      index
        .query("SELECT source FROM target_keys WHERE kind=? AND target=? LIMIT 1", kind, id)
        .first
        &.first
  end

  class ReferenceMap < IndexedMap
    def initialize(index, kind, type)
      super(index, kind)
      @type = type
    end
    def decode(_key, raw) = @type.new(**JSON.parse(raw, symbolize_names: true))
    def []=(key, value)
      super(key, value.to_h)
    end
  end

  class PartMap < IndexedMap
    def decode(key, _raw) = IndexedArray.new(index, "parts:#{key}")
  end
end
