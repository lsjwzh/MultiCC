.PHONY: production start stage image dev check
production:
	cargo build --locked --release --manifest-path native/Cargo.toml --target-dir native/target

start: production
	exec native/target/release/multicc-gateway serve --cwd .

# Fast local loop: debug build, separate target dir so it never scrambles the
# release artifacts in native/target. `MULTICC_RUST_PROFILE=dev` also makes any
# source addon build during startup use the dev profile.
dev:
	cargo build --locked --manifest-path native/Cargo.toml --target-dir native/target-dev
	MULTICC_RUST_PROFILE=dev exec native/target-dev/debug/multicc-gateway serve --cwd .

# L1 verification: type/borrow/interface checks only, skips LLVM codegen and linking.
check:
	cargo check --locked --manifest-path native/Cargo.toml --tests

stage: production
	sh scripts/stage-rust-runtime.sh "$(DESTDIR)"

image:
	docker build -t multicc-rust .
