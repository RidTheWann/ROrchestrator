# Third-party licenses

ROrchestrator's compiled binaries include a minimal set of Go modules matching
`go.mod`. The table covers every direct and indirect dependency linked into
`RO` and `rorch`.

| Module | Version | License | Used for |
|--------|---------|---------|----------|
| [github.com/BurntSushi/toml](https://github.com/BurntSushi/toml) | v1.6.0 | MIT | Parsing and writing TOML configuration |
| [golang.org/x/term](https://pkg.go.dev/golang.org/x/term) | v0.28.0 | BSD-3-Clause | Cross-platform TTY detection, terminal size, and raw-mode line editing |
| [golang.org/x/sys](https://pkg.go.dev/golang.org/x/sys) | v0.29.0 | BSD-3-Clause | Low-level OS terminal/console syscalls (indirect via `golang.org/x/term`) |

Everything else comes from the Go standard library, which is distributed under
Go's BSD-style license (<https://go.dev/LICENSE>).

ROrchestrator does **not** bundle or redistribute the Claude Code CLI or the
Google Antigravity CLI. They are separate products, installed by the user and
governed by their own licenses and terms of service.

To check this list against the current module graph:

```sh
go list -deps -f '{{with .Module}}{{.Path}} {{.Version}}{{end}}' ./cmd/RO ./cmd/rorch | sort -u
```

---

## github.com/BurntSushi/toml (MIT)

```
The MIT License (MIT)

Copyright (c) 2013 TOML authors

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
THE SOFTWARE.
```
