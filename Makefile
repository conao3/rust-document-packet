.PHONY: check
check:
	nix fmt -- --ci
	nix develop --command cargo fmt --all --check
	nix develop --command cargo clippy --locked --all-targets -- -D warnings
	DOCUMENT_PACKET_REQUIRE_POPPLER=1 nix develop --command cargo test --locked
	nix develop --command cargo build --locked
	nix build

.PHONY: fmt
fmt:
	nix fmt

.PHONY: test
test:
	DOCUMENT_PACKET_REQUIRE_POPPLER=1 nix develop --command cargo test --locked

.PHONY: build
build:
	nix build
