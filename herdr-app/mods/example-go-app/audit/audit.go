package audit

import (
	"fmt"
	"os"
	"time"
)

// Write appends a timestamped line to the audit log at path.
func Write(path, msg string) error {
	f, err := os.OpenFile(path, os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o644)
	if err != nil {
		return err
	}
	defer f.Close()
	_, err = fmt.Fprintf(f, "%s %s\n", time.Now().Format(time.RFC3339), msg)
	return err
}
