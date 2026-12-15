VERSION ?= $(shell git describe --tags --always --dirty 2>/dev/null || echo 0.6.0-dev)
COMMIT  ?= $(shell git rev-parse --short HEAD 2>/dev/null)
PKG     := github.com/RidTheWann/ROrchestrator/internal/version
LDFLAGS := -s -w -X $(PKG).Version=$(VERSION) -X $(PKG).Commit=$(COMMIT)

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

# check is what contributors (and CI) should run before a pull request.
check:
	@test -z "$$(gofmt -l .)" || (echo "gofmt needed:"; gofmt -l .; exit 1)
	go vet ./...
	go test ./...

cross:
	GOOS=linux   GOARCH=amd64 go build -o /dev/null ./cmd/RO ./cmd/rorch
	GOOS=linux   GOARCH=arm64 go build -o /dev/null ./cmd/RO ./cmd/rorch
	GOOS=darwin  GOARCH=amd64 go build -o /dev/null ./cmd/RO ./cmd/rorch
	GOOS=darwin  GOARCH=arm64 go build -o /dev/null ./cmd/RO ./cmd/rorch
	GOOS=windows GOARCH=amd64 go build -o /dev/null ./cmd/RO ./cmd/rorch
	GOOS=windows GOARCH=arm64 go build -o /dev/null ./cmd/RO ./cmd/rorch
