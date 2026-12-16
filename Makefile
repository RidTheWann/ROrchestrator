# The version is the nearest git tag (v1.3.1, v1.3.1-4-gabc1234-dirty); without
# tags (a shallow clone or a source archive) it is the version in the source.
SOURCE_VERSION := $(shell sed -n 's/^[[:space:]]*Version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' internal/version/version.go)
VERSION ?= $(shell git describe --tags --dirty 2>/dev/null || echo v$(SOURCE_VERSION))
COMMIT  ?= $(shell git rev-parse --short=12 HEAD 2>/dev/null)
DATE    ?= $(shell date -u +%Y-%m-%dT%H:%M:%SZ)
PKG     := github.com/RidTheWann/ROrchestrator/internal/version
LDFLAGS := -s -w -X $(PKG).Version=$(VERSION) -X $(PKG).Commit=$(COMMIT) -X $(PKG).Date=$(DATE)

# Pinned like CI, so a new tool release cannot change the result.
STATICCHECK := honnef.co/go/tools/cmd/staticcheck@v0.8.2
GOVULNCHECK := golang.org/x/vuln/cmd/govulncheck@v1.11.0

.PHONY: build test vet fmt check cross

build:
	go build -trimpath -ldflags "$(LDFLAGS)" -o RO ./cmd/RO
	go build -trimpath -ldflags "$(LDFLAGS)" -o rorch ./cmd/rorch

test:
	go test ./...

vet:
	go vet ./...

fmt:
	gofmt -w .

# check is what contributors should run before a pull request: the same
# checks as CI (.github/workflows/ci.yml).
check:
	@test -z "$$(gofmt -l .)" || (echo "gofmt needed:"; gofmt -l .; exit 1)
	go vet ./...
	go run $(STATICCHECK) ./...
	go run $(GOVULNCHECK) ./...
	go test -race -count=1 ./...

cross:
	GOOS=linux   GOARCH=amd64 go build -o /dev/null ./cmd/RO ./cmd/rorch
	GOOS=linux   GOARCH=arm64 go build -o /dev/null ./cmd/RO ./cmd/rorch
	GOOS=darwin  GOARCH=amd64 go build -o /dev/null ./cmd/RO ./cmd/rorch
	GOOS=darwin  GOARCH=arm64 go build -o /dev/null ./cmd/RO ./cmd/rorch
	GOOS=windows GOARCH=amd64 go build -o /dev/null ./cmd/RO ./cmd/rorch
	GOOS=windows GOARCH=arm64 go build -o /dev/null ./cmd/RO ./cmd/rorch
