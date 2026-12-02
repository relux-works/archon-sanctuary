GO ?= go

.PHONY: build vet test race spec-sync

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
