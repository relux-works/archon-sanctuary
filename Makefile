GO ?= go
RUST_TEST ?= rust-test
REMOTE ?= work-mac

.PHONY: build vet test race spec-sync rust-lint rust-test rust-prop rust-security rust-proof rust-verify

build:
	$(GO) build -trimpath -o bin/haligward-sanctuary ./cmd/haligward-sanctuary

vet:
	$(GO) vet ./...

test:
	$(GO) test -count=1 ./...

race:
	$(GO) test -race -count=1 ./...

spec-sync:
	axiloom spec sync --commit

rust-lint:
	$(RUST_TEST) --remote $(REMOTE) lint

rust-test:
	$(RUST_TEST) --remote $(REMOTE) test

rust-prop:
	$(RUST_TEST) --remote $(REMOTE) prop

rust-security:
	$(RUST_TEST) --remote $(REMOTE) security

rust-proof:
	$(RUST_TEST) --remote $(REMOTE) proof

rust-verify: rust-lint rust-test rust-prop rust-security rust-proof
