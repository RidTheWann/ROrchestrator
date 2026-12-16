package repl

import (
	"bufio"
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"runtime"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"

	"golang.org/x/term"
)

// escapeSeqTimeout is how long the editor (and the dock) waits after a lone
// ESC (0x1b) byte for trailing CSI/SS3 sequence bytes before treating it as
// a standalone Esc: a sequence can arrive split across reads (ssh, slow
// terminals).
const escapeSeqTimeout = 50 * time.Millisecond

// escapeSeqContTimeout is how long the editor waits for the rest of a key
// sequence once it has begun ("ESC [" seen): a sequence is never mistaken
// for typed text because one of its bytes arrived late.
const escapeSeqContTimeout = 250 * time.Millisecond

// pasteEndTimeout bounds the wait for the bytes of the end-of-paste marker
// ("ESC [201~") inside a bracketed paste.
const pasteEndTimeout = 500 * time.Millisecond

// inputPollInterval is how often the editor, while waiting for a key,
// checks whether it should stop (context canceled) or redraw (resize).
const inputPollInterval = 100 * time.Millisecond

// ErrInterrupted is returned when the user presses Ctrl+C while editing input.
var ErrInterrupted = errors.New("input interrupted")

// Editor provides cross-platform terminal line editing with graceful plain-text
// fallback whenever stdin or stdout is not an interactive TTY (or TERM=dumb).
type Editor struct {
	// shiftTab runs on Shift+Tab (cycling the permission mode).
	shiftTab    func()
	in          io.Reader
	out         io.Writer
	inFile      *os.File
	outFile     *os.File
	interactive bool
	scanner     *bufio.Reader
	ttyReader   *bufio.Reader
	history     *History
	completer   func(prefix string) []string
	// menu returns the slash-command menu lines shown below the input while
	// a command name is typed.
	menu func(prefix string) []string
	// editorCmd overrides $VISUAL/$EDITOR for Ctrl+G (tests).
	editorCmd string
	// frame, when set, draws the interactive input inside a box.
	frame *Frame
	// draft is put in the input when the next line is read (text typed
	// while a task ran).
	draft string
	// ctx, while a prompt is read with ReadPromptContext, stops the read
	// when canceled (SIGTERM at the prompt).
	ctx context.Context
}

// SetDraft puts text in the input the next time a line is read.
func (e *Editor) SetDraft(text string) { e.draft = text }

// SetFrame draws the interactive input inside f (nil restores the plain
// prompt line). It has no effect on piped input.
func (e *Editor) SetFrame(f *Frame) { e.frame = f }

// SetShiftTab sets what Shift+Tab does (the box is redrawn after it).
func (e *Editor) SetShiftTab(f func()) { e.shiftTab = f }

// SetMenu sets the slash-command menu provider.
func (e *Editor) SetMenu(f func(prefix string) []string) { e.menu = f }

// menuLines returns the menu shown for buf (at most 6 lines).
func (e *Editor) menuLines(buf []rune) []string {
	if e.menu == nil || len(buf) == 0 || buf[0] != '/' || strings.ContainsAny(string(buf), " \t") {
		return nil
	}
	lines := e.menu(string(buf))
	if len(lines) > 6 {
		more := len(lines) - 6
		lines = append(lines[:6:6], fmt.Sprintf("… %d more (Tab to complete)", more))
	}
	return lines
}

// externalEditor returns the Ctrl+G editor command line.
func (e *Editor) externalEditor() []string {
	for _, v := range []string{e.editorCmd, os.Getenv("VISUAL"), os.Getenv("EDITOR")} {
		if f := strings.Fields(v); len(f) > 0 {
			return f
		}
	}
	if runtime.GOOS == "windows" {
		return []string{"notepad"}
	}
	return []string{"vi"}
}

// editExternally opens text in the external editor and returns the result.
func (e *Editor) editExternally(text string) (string, error) {
	f, err := os.CreateTemp("", "ro-prompt-*.md")
	if err != nil {
		return "", err
	}
	name := f.Name()
	defer os.Remove(name)
	if _, err := f.WriteString(text); err != nil {
		f.Close()
		return "", err
	}
	if err := f.Close(); err != nil {
		return "", err
	}
	argv := append(e.externalEditor(), name)
	cmd := exec.Command(argv[0], argv[1:]...)
	cmd.Stdin, cmd.Stdout, cmd.Stderr = e.inFile, e.outFile, e.outFile
	if err := cmd.Run(); err != nil {
		return "", fmt.Errorf("editor %s: %w", argv[0], err)
	}
	b, err := os.ReadFile(name)
	if err != nil {
		return "", err
	}
	return strings.TrimRight(string(b), "\r\n"), nil
}

// NewEditor creates a line editor bound to in and out.
func NewEditor(in io.Reader, out io.Writer, hist *History, completer func(string) []string) *Editor {
	e := &Editor{
		in:        in,
		out:       out,
		history:   hist,
		completer: completer,
	}
	if f, ok := in.(*os.File); ok {
		e.inFile = f
	}
	if f, ok := out.(*os.File); ok {
		e.outFile = f
	}
	e.interactive = detectInteractive(e.inFile, e.outFile)
	if e.interactive {
		e.ttyReader = bufio.NewReader(e.inFile)
	} else {
		e.scanner = bufio.NewReader(in)
	}
	return e
}

// EnableVT enables ANSI/VT output processing on Windows console hosts (no-op on
// Unix) and returns a restore callback.
func (e *Editor) EnableVT() func() {
	if !e.interactive {
		return func() {}
	}
	return enableVTOutput(e.outFile)
}

func detectInteractive(inFile, outFile *os.File) bool {
	if inFile == nil || outFile == nil {
		return false
	}
	if os.Getenv("TERM") == "dumb" {
		return false
	}
	return term.IsTerminal(int(inFile.Fd())) && term.IsTerminal(int(outFile.Fd()))
}

// Interactive reports whether raw-mode terminal editing is active.
func (e *Editor) Interactive() bool { return e.interactive }

// Width returns the current terminal column width, defaulting to 80.
func (e *Editor) Width() int {
	if e.outFile != nil && term.IsTerminal(int(e.outFile.Fd())) {
		if w, _, err := term.GetSize(int(e.outFile.Fd())); err == nil && w > 0 {
			return w
		}
	}
	return 80
}

// Height returns the terminal row count, or 0 when unknown.
func (e *Editor) Height() int {
	if e.outFile != nil && term.IsTerminal(int(e.outFile.Fd())) {
		if _, h, err := term.GetSize(int(e.outFile.Fd())); err == nil && h > 0 {
			return h
		}
	}
	return 0
}

// ReadPrompt reads a complete single-line or multiline user prompt.
//
// Multiline entry is supported via:
//   - trailing backslash (`\`) at the end of a line,
//   - triple-quote block (`"""` ... `"""`),
//   - Alt+Enter or Ctrl+J in interactive TTY mode, or
//   - bracketed paste in interactive TTY mode.
func (e *Editor) ReadPrompt(prompt, contPrompt string) (string, error) {
	return e.ReadPromptContext(context.Background(), prompt, contPrompt)
}

// ReadPromptContext is ReadPrompt that gives up when ctx is canceled: in
// interactive mode the terminal is restored and ctx's error returned.
func (e *Editor) ReadPromptContext(ctx context.Context, prompt, contPrompt string) (string, error) {
	if ctx == nil {
		ctx = context.Background()
	}
	if err := ctx.Err(); err != nil {
		return "", err
	}
	e.ctx = ctx
	defer func() { e.ctx = nil }()
	if !e.interactive {
		return e.readPlain(prompt, contPrompt)
	}
	return e.readTTY(prompt, contPrompt)
}

// readPlain reads input in non-TTY / piped / dumb-terminal mode with zero raw
// terminal sequences.
func (e *Editor) readPlain(prompt, contPrompt string) (string, error) {
	var lines []string
	inBlock := false
	first := true
	for {
		if first {
			fmt.Fprint(e.out, prompt)
			first = false
		} else {
			fmt.Fprint(e.out, contPrompt)
		}
		line, err := e.scanner.ReadString('\n')
		if err != nil && !errors.Is(err, io.EOF) {
			return "", err
		}
		eof := errors.Is(err, io.EOF)
		line = strings.TrimRight(line, "\r\n")
		if eof && line == "" && len(lines) == 0 {
			return "", io.EOF
		}

		trimmed := strings.TrimSpace(line)
		if !inBlock && len(lines) == 0 && strings.HasPrefix(trimmed, `"""`) {
			rest := strings.TrimPrefix(trimmed, `"""`)
			if strings.HasSuffix(rest, `"""`) && len(rest) >= 3 {
				return strings.TrimSuffix(rest, `"""`), nil
			}
			inBlock = true
			if rest != "" {
				lines = append(lines, rest)
			}
			if eof {
				return strings.Join(lines, "\n"), nil
			}
			continue
		}
		if inBlock {
			if strings.HasSuffix(trimmed, `"""`) {
				before := strings.TrimSuffix(line, `"""`)
				if strings.TrimSpace(before) != "" {
					lines = append(lines, before)
				}
				return strings.Join(lines, "\n"), nil
			}
			lines = append(lines, line)
			if eof {
				return strings.Join(lines, "\n"), nil
			}
			continue
		}

		if strings.HasSuffix(line, `\`) && !strings.HasSuffix(line, `\\`) {
			lines = append(lines, strings.TrimSuffix(line, `\`))
			if eof {
				return strings.Join(lines, "\n"), nil
			}
			continue
		}
		lines = append(lines, line)
		return strings.Join(lines, "\n"), nil
	}
}

// readTTY reads a prompt in interactive TTY mode using raw mode ONLY while
// reading, restoring cooked mode immediately before returning so agent output
// and subprocesses behave normally.
func (e *Editor) readTTY(prompt, contPrompt string) (string, error) {
	var lines []string
	inBlock := false
	for {
		p := prompt
		if len(lines) > 0 || inBlock {
			p = contPrompt
		}
		line, extraNewline, err := e.readLineRaw(p, len(lines) == 0 && !inBlock)
		if err != nil {
			return "", err
		}
		if extraNewline {
			lines = append(lines, line)
			continue
		}

		trimmed := strings.TrimSpace(line)
		if !inBlock && len(lines) == 0 && strings.HasPrefix(trimmed, `"""`) {
			rest := strings.TrimPrefix(trimmed, `"""`)
			if strings.HasSuffix(rest, `"""`) && len(rest) >= 3 {
				return strings.TrimSuffix(rest, `"""`), nil
			}
			inBlock = true
			if rest != "" {
				lines = append(lines, rest)
			}
			continue
		}
		if inBlock {
			if strings.HasSuffix(trimmed, `"""`) {
				before := strings.TrimSuffix(line, `"""`)
				if strings.TrimSpace(before) != "" {
					lines = append(lines, before)
				}
				return strings.Join(lines, "\n"), nil
			}
			lines = append(lines, line)
			continue
		}

		if strings.HasSuffix(line, `\`) && !strings.HasSuffix(line, `\\`) {
			lines = append(lines, strings.TrimSuffix(line, `\`))
			continue
		}
		lines = append(lines, line)
		return strings.Join(lines, "\n"), nil
	}
}

// readLineRaw edits one visual line in raw mode and returns (line, continueMultiline, err).
func (e *Editor) readLineRaw(prompt string, first bool) (string, bool, error) {
	fd := int(e.inFile.Fd())
	oldState, err := term.MakeRaw(fd)
	if err != nil {
		// Fallback to plain line reading if raw mode fails on an unusual terminal.
		e.interactive = false
		e.scanner = bufio.NewReader(e.in)
		s, perr := e.readPlain(prompt, prompt)
		return s, false, perr
	}
	defer func() { _ = term.Restore(fd, oldState) }()

	restoreVT := enableVTOutput(e.outFile)
	defer restoreVT()

	// Enable bracketed paste so multi-line pastes do not auto-submit mid-block.
	_, _ = io.WriteString(e.out, "\x1b[?2004h")
	defer func() { _, _ = io.WriteString(e.out, "\x1b[?2004l") }()

	if e.history != nil {
		e.history.ResetNav()
	}

	var buf []rune
	cursor := 0
	prevRows := 1
	prevCursorRow := 0
	inPaste := false
	var pastedLines []string
	if e.draft != "" {
		lines := strings.Split(e.draft, "\n")
		pastedLines, buf = lines[:len(lines)-1], []rune(lines[len(lines)-1])
		cursor = len(buf)
		e.draft = ""
	}
	var redraw func()
	// Ctrl+R reverse history search state.
	searching := false
	var query []rune
	searchIdx := 0
	var savedBuf []rune
	origPrompt := prompt
	setSearchPrompt := func(found bool) {
		label := "reverse-i-search"
		if !found && len(query) > 0 {
			label = "failing reverse-i-search"
		}
		prompt = "(" + label + ")`" + string(query) + "': "
	}
	endSearch := func(accept bool) {
		searching = false
		prompt = origPrompt
		if !accept {
			buf = savedBuf
		}
		cursor = len(buf)
		redraw()
	}

	var fv *frameView
	if e.frame != nil {
		fv = &frameView{f: e.frame, width: e.Width}
	}

	redraw = func() {
		if fv != nil {
			var notes, menu []string
			if len(pastedLines) > 0 {
				notes = []string{fmt.Sprintf("[%d more pasted lines above; Enter sends, Esc discards]", len(pastedLines))}
			}
			if !searching {
				menu = e.menuLines(buf)
			}
			_, _ = io.WriteString(e.out, fv.render(prompt, buf, cursor, e.Width(), notes, menu))
			return
		}
		width := e.Width()
		if width < 10 {
			width = 80
		}
		promptLen := visibleLen(prompt)

		// Move back to the top row of our previous render, then clear below.
		var sb strings.Builder
		if prevCursorRow > 0 {
			fmt.Fprintf(&sb, "\x1b[%dA", prevCursorRow)
		}
		sb.WriteString("\r\x1b[J")
		sb.WriteString(prompt)
		sb.WriteString(string(buf))

		totalCols := promptLen + runeDisplayLen(buf)
		totalRows := 1
		if totalCols > 0 {
			totalRows = (totalCols-1)/width + 1
			if totalCols%width == 0 {
				// Terminal cursor sits on the next row after filling exact width.
				totalRows++
				sb.WriteString(" \b")
			}
		}

		cursorCols := promptLen + runeDisplayLen(buf[:cursor])
		cursorRow := cursorCols / width
		cursorCol := cursorCols % width
		endRow := totalCols / width

		menuRows := 0
		if !searching {
			for _, l := range e.menuLines(buf) {
				sb.WriteString("\r\n\x1b[2K\x1b[2m" + truncateText(l, width-1) + "\x1b[0m")
				menuRows++
			}
		}
		if diff := endRow - cursorRow + menuRows; diff > 0 {
			fmt.Fprintf(&sb, "\x1b[%dA", diff)
		}
		sb.WriteByte('\r')
		if cursorCol > 0 {
			fmt.Fprintf(&sb, "\x1b[%dC", cursorCol)
		}

		prevRows = totalRows
		prevCursorRow = cursorRow
		_, _ = io.WriteString(e.out, sb.String())
	}

	// finishLine ends the edit without submitting: with a frame the box is
	// erased, otherwise the typed line stays and the cursor moves below it.
	finishLine := func() {
		if fv != nil {
			_, _ = io.WriteString(e.out, fv.clear())
			return
		}
		// Move to end of current input before printing CRLF so wrapped lines stay intact.
		width := e.Width()
		if width < 10 {
			width = 80
		}
		totalCols := visibleLen(prompt) + runeDisplayLen(buf)
		endRow := totalCols / width
		if diff := endRow - prevCursorRow; diff > 0 {
			_, _ = fmt.Fprintf(e.out, "\x1b[%dB", diff)
		}
		// Erase the slash menu (if any) below the input.
		_, _ = io.WriteString(e.out, "\r\n\x1b[J")
		_ = prevRows
	}
	// submitLine ends the edit with text accepted: with a frame the box is
	// replaced by the echoed text.
	submitLine := func(text string) {
		if fv != nil {
			_, _ = io.WriteString(e.out, fv.echo(origPrompt, text, first, e.Width()))
			return
		}
		finishLine()
	}

	redraw()

	if e.ttyReader == nil {
		e.ttyReader = bufio.NewReader(e.inFile)
	}
	reader := e.ttyReader
	ctx := e.ctx
	if ctx == nil {
		ctx = context.Background()
	}
	resize := newResizeWatch(e.Width)
	defer resize.stop()
	// nextByte waits for a key without blocking in read: it gives up when
	// ctx is canceled and redraws the input when the terminal is resized.
	nextByte := func() (byte, error) {
		for reader.Buffered() == 0 {
			if err := ctx.Err(); err != nil {
				return 0, err
			}
			if waitForInput(e.inFile, inputPollInterval) {
				break
			}
			if resize.resized() {
				redraw()
			}
		}
		return reader.ReadByte()
	}
	// pasteCR is set after a pasted "\r", so the "\n" of a "\r\n" line
	// break does not start a second line.
	pasteCR := false
	for {
		b, err := nextByte()
		if err != nil {
			finishLine()
			return "", false, err
		}

		// During bracketed paste, accumulate text verbatim (newlines join lines).
		if inPaste {
			afterCR := pasteCR
			pasteCR = false
			if b == 0x1b {
				seq := readEscapeSeqTimeout(reader, e.inFile, pasteEndTimeout, pasteEndTimeout)
				if seq == "[201~" {
					inPaste = false
					redraw()
					continue
				}
			}
			if b == '\n' && afterCR {
				continue
			}
			if b == '\r' || b == '\n' {
				pastedLines = append(pastedLines, string(buf))
				buf = nil
				cursor = 0
				pasteCR = b == '\r'
				continue
			}
			r := readUTF8Rune(b, reader)
			if r != utf8.RuneError && (r >= 0x20 || r == '\t') {
				buf = insertRune(buf, cursor, r)
				cursor++
			}
			continue
		}

		if searching {
			switch {
			case b == 0x12: // Ctrl+R again: older match
				if e.history != nil {
					if m, i, ok := e.history.Search(string(query), searchIdx); ok {
						buf, searchIdx = []rune(m), i
					}
				}
				setSearchPrompt(true)
				cursor = len(buf)
				redraw()
			case b == 0x7f || b == 0x08:
				if len(query) > 0 {
					query = query[:len(query)-1]
					m, i, ok := e.history.Search(string(query), 0)
					if ok {
						buf, searchIdx = []rune(m), i
					}
					setSearchPrompt(ok)
					cursor = len(buf)
					redraw()
				}
			case b == '\r' || b == '\n':
				endSearch(true)
			case b == 0x03 || b == 0x07: // Ctrl+C / Ctrl+G: cancel
				endSearch(false)
			case b == 0x1b:
				_ = readEscapeSeq(reader, e.inFile)
				endSearch(false)
			case b >= 0x20:
				r := readUTF8Rune(b, reader)
				if r != utf8.RuneError {
					query = append(query, r)
					m, i, ok := e.history.Search(string(query), searchIdx+1)
					if ok {
						buf, searchIdx = []rune(m), i
					}
					setSearchPrompt(ok)
					cursor = len(buf)
					redraw()
				}
			default:
				endSearch(true)
			}
			continue
		}

		switch b {
		case 0x03: // Ctrl+C
			finishLine()
			return "", false, ErrInterrupted

		case 0x12: // Ctrl+R: reverse history search
			if e.history != nil && e.history.Len() > 0 {
				searching, query, savedBuf, searchIdx = true, nil, buf, e.history.Len()
				setSearchPrompt(true)
				redraw()
			}

		case 0x07: // Ctrl+G: compose in the external editor
			text := strings.Join(append(append([]string{}, pastedLines...), string(buf)), "\n")
			finishLine()
			_ = term.Restore(fd, oldState)
			_, _ = io.WriteString(e.out, "\x1b[?2004l")
			edited, eerr := e.editExternally(text)
			if st, rerr := term.MakeRaw(fd); rerr == nil {
				oldState = st
			}
			_, _ = io.WriteString(e.out, "\x1b[?2004h")
			if eerr != nil {
				_, _ = io.WriteString(e.out, "editor failed: "+eerr.Error()+"\r\n")
			} else {
				lines := strings.Split(edited, "\n")
				pastedLines = lines[:len(lines)-1]
				buf = []rune(lines[len(lines)-1])
				if len(pastedLines) > 0 {
					_, _ = fmt.Fprintf(e.out, "\x1b[2m[%d lines from the editor; Enter sends, Esc discards]\x1b[0m\r\n", len(lines))
				}
			}
			cursor = len(buf)
			prevRows, prevCursorRow = 1, 0
			redraw()

		case 0x04: // Ctrl+D
			if len(buf) == 0 && len(pastedLines) == 0 {
				finishLine()
				return "", false, io.EOF
			}
			if cursor < len(buf) {
				buf = append(buf[:cursor], buf[cursor+1:]...)
				redraw()
			}

		case '\r': // Enter
			if len(pastedLines) > 0 {
				pastedLines = append(pastedLines, string(buf))
				text := strings.Join(pastedLines, "\n")
				submitLine(text)
				return text, false, nil
			}
			submitLine(string(buf))
			return string(buf), false, nil

		case '\n': // Ctrl+J -> multiline continuation
			text := strings.Join(append(pastedLines, string(buf)), "\n")
			submitLine(text)
			return text, true, nil

		case 0x7f, 0x08: // Backspace
			if cursor > 0 {
				buf = append(buf[:cursor-1], buf[cursor:]...)
				cursor--
				redraw()
			}

		case 0x01: // Ctrl+A (Home)
			cursor = 0
			redraw()

		case 0x05: // Ctrl+E (End)
			cursor = len(buf)
			redraw()

		case 0x02: // Ctrl+B (Left)
			if cursor > 0 {
				cursor--
				redraw()
			}

		case 0x06: // Ctrl+F (Right)
			if cursor < len(buf) {
				cursor++
				redraw()
			}

		case 0x10: // Ctrl+P (History Up)
			if e.history != nil {
				if prev, ok := e.history.Prev(string(buf)); ok {
					buf = []rune(prev)
					cursor = len(buf)
					redraw()
				}
			}

		case 0x0e: // Ctrl+N (History Down)
			if e.history != nil {
				if next, ok := e.history.Next(); ok {
					buf = []rune(next)
					cursor = len(buf)
					redraw()
				}
			}

		case 0x15: // Ctrl+U (Clear line)
			buf = nil
			pastedLines = nil
			cursor = 0
			redraw()

		case 0x0b: // Ctrl+K (Kill to end of line)
			buf = buf[:cursor]
			redraw()

		case 0x17: // Ctrl+W (Kill previous word)
			if cursor > 0 {
				newCur := cursor
				for newCur > 0 && unicode.IsSpace(buf[newCur-1]) {
					newCur--
				}
				for newCur > 0 && !unicode.IsSpace(buf[newCur-1]) {
					newCur--
				}
				buf = append(buf[:newCur], buf[cursor:]...)
				cursor = newCur
				redraw()
			}

		case 0x0c: // Ctrl+L (Clear screen and redraw)
			_, _ = io.WriteString(e.out, "\x1b[2J\x1b[H")
			prevRows = 1
			prevCursorRow = 0
			if fv != nil {
				fv.cursorRow = 0
			}
			redraw()

		case 0x09: // Tab (slash command & @file completion)
			if e.completer != nil && cursor == len(buf) {
				prefix := string(buf)
				matches := e.completer(prefix)
				if len(matches) == 1 {
					buf = []rune(matches[0])
					cursor = len(buf)
					redraw()
				} else if len(matches) > 1 {
					lcp := longestCommonPrefix(matches)
					if len(lcp) > len(prefix) {
						buf = []rune(lcp)
						cursor = len(buf)
						redraw()
					} else {
						finishLine()
						display := matches
						const maxShow = 12
						extra := 0
						if len(display) > maxShow {
							extra = len(display) - maxShow
							display = display[:maxShow]
						}
						// For @file completions mid-sentence, show just the trailing token.
						labels := make([]string, len(display))
						for i, m := range display {
							if idx := strings.LastIndex(m, " @"); idx >= 0 {
								labels[i] = m[idx+1:]
							} else {
								labels[i] = m
							}
						}
						lineStr := "  " + strings.Join(labels, "  ")
						if extra > 0 {
							lineStr += fmt.Sprintf("  (+%d more)", extra)
						}
						_, _ = io.WriteString(e.out, lineStr+"\r\n")
						prevRows = 1
						prevCursorRow = 0
						redraw()
					}
				}
			}

		case 0x1b: // Escape sequence
			seq := readEscapeSeq(reader, e.inFile)
			switch seq {
			case "": // Esc alone: discard the input
				buf, pastedLines, cursor = nil, nil, 0
				redraw()
			case "[200~": // Bracketed paste start
				inPaste = true
			case "\r", "\n": // Alt+Enter -> multiline continuation
				text := strings.Join(append(pastedLines, string(buf)), "\n")
				submitLine(text)
				return text, true, nil
			case "[A": // Up
				if e.history != nil {
					if prev, ok := e.history.Prev(string(buf)); ok {
						buf = []rune(prev)
						cursor = len(buf)
						redraw()
					}
				}
			case "[B": // Down
				if e.history != nil {
					if next, ok := e.history.Next(); ok {
						buf = []rune(next)
						cursor = len(buf)
						redraw()
					}
				}
			case "[C": // Right
				if cursor < len(buf) {
					cursor++
					redraw()
				}
			case "[D": // Left
				if cursor > 0 {
					cursor--
					redraw()
				}
			case "[H", "[1~", "OH": // Home
				cursor = 0
				redraw()
			case "[F", "[4~", "OF": // End
				cursor = len(buf)
				redraw()
			case "[Z": // Shift+Tab
				if e.shiftTab != nil {
					e.shiftTab()
					redraw()
				}
			case "[3~": // Delete
				if cursor < len(buf) {
					buf = append(buf[:cursor], buf[cursor+1:]...)
					redraw()
				}
			case "b", "[1;5D", "[5D": // Alt+B / Ctrl+Left (word left)
				for cursor > 0 && unicode.IsSpace(buf[cursor-1]) {
					cursor--
				}
				for cursor > 0 && !unicode.IsSpace(buf[cursor-1]) {
					cursor--
				}
				redraw()
			case "f", "[1;5C", "[5C": // Alt+F / Ctrl+Right (word right)
				for cursor < len(buf) && !unicode.IsSpace(buf[cursor]) {
					cursor++
				}
				for cursor < len(buf) && unicode.IsSpace(buf[cursor]) {
					cursor++
				}
				redraw()
			}

		default:
			if b >= 0x20 {
				r := readUTF8Rune(b, reader)
				if r != utf8.RuneError {
					buf = insertRune(buf, cursor, r)
					cursor++
					redraw()
				}
			}
		}
	}
}

func readByteWithTimeout(r *bufio.Reader, inFile *os.File, timeout time.Duration) (byte, bool) {
	if r.Buffered() > 0 {
		b, err := r.ReadByte()
		return b, err == nil
	}
	if inFile != nil && !stdinHasPendingInput(inFile, timeout) {
		return 0, false
	}
	b, err := r.ReadByte()
	return b, err == nil
}

// readEscapeSeq reads the rest of a key sequence after ESC ("" for a lone
// Esc).
func readEscapeSeq(r *bufio.Reader, inFile *os.File) string {
	return readEscapeSeqTimeout(r, inFile, escapeSeqTimeout, escapeSeqContTimeout)
}

// readEscapeSeqTimeout is readEscapeSeq with the wait for the byte after ESC
// (first) and for the bytes of a sequence once begun (cont).
func readEscapeSeqTimeout(r *bufio.Reader, inFile *os.File, first, cont time.Duration) string {
	b1, ok := readByteWithTimeout(r, inFile, first)
	if !ok {
		return ""
	}
	if b1 == '\r' || b1 == '\n' {
		return string(b1)
	}
	if b1 == '[' {
		var sb strings.Builder
		sb.WriteByte('[')
		for i := 0; i < 8; i++ {
			b, ok := readByteWithTimeout(r, inFile, cont)
			if !ok {
				break
			}
			sb.WriteByte(b)
			if (b >= 'A' && b <= 'Z') || (b >= 'a' && b <= 'z') || b == '~' {
				break
			}
		}
		return sb.String()
	}
	if b1 == 'O' {
		b2, ok := readByteWithTimeout(r, inFile, cont)
		if !ok {
			return "O"
		}
		return "O" + string(b2)
	}
	return string(b1)
}

func readUTF8Rune(first byte, r *bufio.Reader) rune {
	if first < 0x80 {
		return rune(first)
	}
	var seq [4]byte
	seq[0] = first
	need := 2
	switch {
	case first&0xe0 == 0xc0:
		need = 2
	case first&0xf0 == 0xe0:
		need = 3
	case first&0xf8 == 0xf0:
		need = 4
	default:
		return utf8.RuneError
	}
	for i := 1; i < need; i++ {
		b, err := r.ReadByte()
		if err != nil {
			return utf8.RuneError
		}
		seq[i] = b
	}
	ru, _ := utf8.DecodeRune(seq[:need])
	return ru
}

func insertRune(buf []rune, idx int, r rune) []rune {
	buf = append(buf, 0)
	copy(buf[idx+1:], buf[idx:])
	buf[idx] = r
	return buf
}

func runeDisplayLen(rs []rune) int {
	n := 0
	for _, r := range rs {
		n += runeWidth(r)
	}
	return n
}

// longestCommonPrefix returns the longest prefix shared by every string in
// ss, never ending in the middle of a UTF-8 character.
func longestCommonPrefix(ss []string) string {
	if len(ss) == 0 {
		return ""
	}
	p := ss[0]
	for _, s := range ss[1:] {
		n := 0
		for n < len(p) && n < len(s) && p[n] == s[n] {
			n++
		}
		p = p[:n]
	}
	// Back off to a character boundary: drop the bytes of a character the
	// strings start alike but end differently.
	for len(p) > 0 {
		if r, size := utf8.DecodeLastRuneInString(p); r != utf8.RuneError || size != 1 {
			break
		}
		p = p[:len(p)-1]
	}
	return p
}
