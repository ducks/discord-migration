.PHONY: lint test install-hooks release verify-release benchmark

lint: test
	prettier --check web scripts/review-browser.cjs
	ruby -c importer/index.rb
	ruby -c importer/scale_runner.rb
	ruby -c importer/bundle.rb
	ruby -c importer/discourse.rb
	ruby -c importer/chat.rb
	ruby -c importer/chat_spec.rb
	ruby -c importer/package_chat_spec.rb
	ruby -c importer/run.rb
	ruby -c importer/compatibility.rb
	ruby -c importer/compatibility_spec.rb
	ruby -c importer/claim.rb
	ruby -c importer/claim_run.rb
	ruby -c importer/claim_spec.rb
	ruby -c importer/fidelity.rb
	ruby -c scripts/check_intermediate.rb
	ruby -c importer/test_store.rb
	ruby -c importer/package_spec.rb
	ruby -c importer/native.rb
	ruby -c importer/native_run.rb
	ruby -c importer/native_spec.rb
	python3 -m unittest discover -s tests/packaging -v
	python3 -m unittest discover -s tests/intermediate -v
	cargo fmt --check
	cargo clippy --locked --all-targets -- -D warnings
	git diff --check
	git diff --cached --check

test:
	cargo test --locked
	cargo build --locked
	python3 -m unittest discover -s tests/discord -v
	python3 scripts/check_specs.py

install-hooks:
	@test ! -e .git/hooks/pre-commit || { echo "Existing pre-commit hook left intact; integrate make lint manually."; exit 1; }
	cp scripts/pre-commit .git/hooks/pre-commit
	chmod +x .git/hooks/pre-commit

release:
	@test -n "$(RELEASE_DATE)" || { echo "Set RELEASE_DATE=YYYYMMDD; creates local artifacts only."; exit 1; }
	python3 scripts/package.py --date "$(RELEASE_DATE)"

verify-release: lint review-browser test-intermediate-native test-native-loader test-chat-importer
	DISCORD_MIGRATION_RECOVERY_DRILL=1 $(MAKE) test-importer

benchmark:
	cargo build --release --locked --offline
	python3 scripts/benchmark.py --output "$(BENCHMARK_OUTPUT)"

.PHONY: review-browser
review-browser:
	cargo build --locked
	node scripts/review-browser.cjs

.PHONY: test-importer
test-importer:
	bash scripts/test-importer.sh

.PHONY: test-intermediate-native
test-intermediate-native:
	bash scripts/test-intermediate-native.sh

.PHONY: test-package
test-package:
	bash scripts/test-package.sh

.PHONY: test-native-loader
test-native-loader:
	bash scripts/test-native-loader.sh

.PHONY: test-chat-importer
test-chat-importer:
	bash scripts/test-chat-importer.sh
