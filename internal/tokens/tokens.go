// Package tokens provides local token-count estimates.
//
// These are ESTIMATES. Real tokenizers differ per model and are not
// available locally without network calls or large dependencies. Every value
// produced here must be labelled as an estimate wherever it is displayed;
// provider-reported usage is tracked separately.
package tokens

import "unicode"

// Estimate returns an approximate token count for s.
//
// The heuristic counts word-like runs and punctuation separately: modern BPE
// tokenizers emit roughly one token per short word, about one per 5
// characters of long identifiers, and usually one per punctuation symbol.
// It is adequate for budgeting context, never for billing.
func Estimate(s string) int {
	if s == "" {
		return 0
	}
	n := 0
	run := 0
	flush := func() {
		switch {
		case run == 0:
		case run <= 7:
			n++ // common words and short identifiers are usually one token
		default:
			n += (run + 4) / 5
		}
		run = 0
	}
	for _, r := range s {
		switch {
		case unicode.IsLetter(r) || unicode.IsDigit(r) || r == '_':
			if r > unicode.MaxASCII {
				// Non-Latin scripts tokenize much more densely.
				flush()
				n++
				continue
			}
			run++
		case unicode.IsSpace(r):
			flush()
			if r == '\n' {
				n++
			}
		default:
			flush()
			n++
		}
	}
	flush()
	return n
}

// EstimateBytes estimates tokens for a byte slice.
func EstimateBytes(b []byte) int { return Estimate(string(b)) }
