package index

import (
	"regexp"
	"sort"
	"strings"
	"unicode"
)

var identRe = regexp.MustCompile(`[A-Za-z_][A-Za-z0-9_]*`)

// stopwords are language keywords and very common English words that carry
// no retrieval signal.
var stopwords = map[string]bool{}

func init() {
	for _, w := range strings.Fields(`a an and are as at be but by can do does for from has have how i if in into is it its
		my no not of on or our should so that the their them then there these this to was we were what when where which
		who why will with you your please make want need add use using also all any each new get set some fix
		func function return var let const else elif true false nil null none self this import package from export default
		class def type struct interface int string bool err error ok public private protected static void new range
		while break continue case switch try catch finally throw throws async await yield go defer chan map make len append`) {
		stopwords[w] = true
	}
}

// SplitIdentifier splits camelCase, PascalCase, snake_case and kebab-case
// identifiers into lower-case parts.
func SplitIdentifier(s string) []string {
	var parts []string
	for _, chunk := range strings.FieldsFunc(s, func(r rune) bool { return r == '_' || r == '-' || r == '.' || r == '/' }) {
		runes := []rune(chunk)
		start := 0
		for i := 1; i < len(runes); i++ {
			prev, cur := runes[i-1], runes[i]
			next := rune(0)
			if i+1 < len(runes) {
				next = runes[i+1]
			}
			boundary := (unicode.IsLower(prev) && unicode.IsUpper(cur)) ||
				(unicode.IsUpper(prev) && unicode.IsUpper(cur) && next != 0 && unicode.IsLower(next)) ||
				(unicode.IsLetter(prev) && unicode.IsDigit(cur)) || (unicode.IsDigit(prev) && unicode.IsLetter(cur))
			if boundary {
				parts = append(parts, strings.ToLower(string(runes[start:i])))
				start = i
			}
		}
		parts = append(parts, strings.ToLower(string(runes[start:])))
	}
	return parts
}

// Stem applies a light, deterministic suffix stripping so that inflected
// forms share a key ("resume"/"resumes"/"resumed" → "resum", "tests"/
// "testing" → "test", "handler"/"handle" → "handl"). It is applied to both
// query and document terms, so only consistency matters, not linguistics.
func Stem(w string) string {
	if len(w) <= 4 {
		return w
	}
	n := len(w)
	switch {
	case strings.HasSuffix(w, "ies") && n > 5:
		w = w[:n-3] + "y"
	case strings.HasSuffix(w, "sses"):
		w = w[:n-2]
	case strings.HasSuffix(w, "es") && hasAnySuffix(w[:n-2], "x", "z", "ch", "sh", "ss"):
		w = w[:n-2]
	case strings.HasSuffix(w, "s") && !hasAnySuffix(w, "ss", "us", "is"):
		w = w[:n-1]
	}
	for _, suf := range []string{"ing", "ed", "er"} {
		if strings.HasSuffix(w, suf) && len(w)-len(suf) >= 4 {
			w = w[:len(w)-len(suf)]
			break
		}
	}
	if strings.HasSuffix(w, "e") && len(w) > 4 {
		w = w[:len(w)-1]
	}
	return w
}

func hasAnySuffix(s string, sufs ...string) bool {
	for _, x := range sufs {
		if strings.HasSuffix(s, x) {
			return true
		}
	}
	return false
}

// Terms extracts weighted retrieval terms from text: identifier parts (and
// whole identifiers), lower-cased, stemmed, without stopwords.
func Terms(s string) map[string]int {
	out := map[string]int{}
	for _, id := range identRe.FindAllString(s, -1) {
		if len(id) < 2 {
			continue
		}
		parts := SplitIdentifier(id)
		if len(parts) > 1 {
			whole := strings.ToLower(id)
			if !stopwords[whole] {
				out[whole]++
			}
		}
		for _, p := range parts {
			if len(p) < 2 || stopwords[p] || isNumber(p) {
				continue
			}
			out[Stem(p)]++
		}
	}
	return out
}

func isNumber(s string) bool {
	for _, r := range s {
		if !unicode.IsDigit(r) {
			return false
		}
	}
	return true
}

// TopTerms keeps the n highest-frequency terms (ties broken alphabetically
// for determinism).
func TopTerms(m map[string]int, n int) map[string]int {
	if len(m) <= n {
		return m
	}
	type kv struct {
		k string
		v int
	}
	all := make([]kv, 0, len(m))
	for k, v := range m {
		all = append(all, kv{k, v})
	}
	sort.Slice(all, func(i, j int) bool {
		if all[i].v != all[j].v {
			return all[i].v > all[j].v
		}
		return all[i].k < all[j].k
	})
	out := make(map[string]int, n)
	for _, e := range all[:n] {
		out[e.k] = e.v
	}
	return out
}
