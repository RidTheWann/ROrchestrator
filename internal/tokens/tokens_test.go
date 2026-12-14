package tokens

import (
	"strings"
	"testing"
)

func TestEstimate(t *testing.T) {
	if Estimate("") != 0 {
		t.Fatal("empty")
	}
	if got := Estimate("hello world"); got != 2 {
		t.Fatalf("hello world = %d", got)
	}
	code := "func (s *Server) handleRequest(w http.ResponseWriter, r *http.Request) {\n\treturn\n}\n"
	got := Estimate(code)
	// ~88 chars of dense code: expect between 15 and 45 tokens.
	if got < 15 || got > 45 {
		t.Fatalf("code estimate %d out of range", got)
	}
	big := strings.Repeat(code, 100)
	if Estimate(big) != 100*got {
		t.Fatal("estimate should be additive for repeated blocks")
	}
}
