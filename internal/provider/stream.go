package provider

import (
	"context"

	"github.com/RidTheWann/ROrchestrator/internal/procexec"
)

// StreamParser converts a provider's stdout lines into normalized events.
type StreamParser interface {
	// Line handles one stdout line and returns zero or more events.
	Line(line []byte, truncated bool) []Event
	// Finish is called once after the process exits and must return exactly
	// one terminal event (EventResult or EventError).
	Finish(res procexec.Result, runErr error) Event
}

// StreamRun starts spec, feeds stdout to parser and returns the event channel.
// The channel is closed after the terminal event. Consumers must drain it.
func StreamRun(ctx context.Context, spec procexec.Spec, parser StreamParser) <-chan Event {
	ch := make(chan Event, 64)
	go func() {
		defer close(ch)
		res, err := procexec.Stream(ctx, spec, func(line []byte, truncated bool) {
			for _, ev := range parser.Line(line, truncated) {
				ch <- ev
			}
		})
		ch <- parser.Finish(res, err)
	}()
	return ch
}
