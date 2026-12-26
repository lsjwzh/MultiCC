.PHONY: production start stage image dev check gc
CARGO_LOW := sh scripts/cargo-low-impact.sh
RUNTIME_PKGS := -p multicc-core -p multicc-gateway -p multicc-writer-launcher -p multicc-remote -p multicc-cdpd
RUNTIME_BINS := --bin restart-supervisor --bin multicc-gateway --bin multicc-writer --bin multicc-remote --bin multicc-cdpd

production:
	$(CARGO_LOW) build --locked --release --manifest-path native/Cargo.toml --target-dir native/target $(RUNTIME_PKGS) $(RUNTIME_BINS)

start: production
	exec native/target/release/multicc-gateway serve --cwd .

# Fast local loop: debug build sharing native/target (Cargo isolates debug/ and
# release/ subdirectories and reuses dependencies from the shared build-dir).
dev:
	$(CARGO_LOW) build --locked --manifest-path native/Cargo.toml --target-dir native/target $(RUNTIME_PKGS) $(RUNTIME_BINS)
	MULTICC_RUST_PROFILE=dev exec native/target/debug/multicc-gateway serve --cwd .

# L1 verification: type/borrow/interface checks only, skips LLVM codegen and linking.
check:
	$(CARGO_LOW) check --locked --manifest-path native/Cargo.toml --tests

gc:
	node scripts/cargo-gc.js

stage: production
	sh scripts/stage-rust-runtime.sh "$(DESTDIR)"

image:
	docker build -t multicc-rust .
