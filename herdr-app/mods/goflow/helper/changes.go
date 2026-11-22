package main

import (
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
)

// changes returns the lines of .go files changed since the branch left the
// default branch: commits, uncommitted edits, and untracked files (whole).
// Keyed by absolute path, a deleted file with no lines; show reads a file as
// it was at the fork (nil if it wasn't there). Empty outside git.
func changes(dir string) (string, func(string) []byte, map[string][][2]int) {
	git := func(args ...string) string {
		cmd := exec.Command("git", args...)
		cmd.Dir = dir
		out, err := cmd.Output()
		if err != nil {
			return ""
		}
		return strings.TrimSpace(string(out))
	}
	top := git("rev-parse", "--show-toplevel")
	if top == "" {
		return "", nil, nil
	}
	base := git("rev-parse", "--abbrev-ref", "origin/HEAD")
	for _, b := range []string{"origin/main", "origin/master", "main", "master"} {
		if base != "" {
			break
		}
		if git("rev-parse", "--verify", "--quiet", b) != "" {
			base = b
		}
	}
	if base == "" {
		return "", nil, nil
	}
	fork := git("merge-base", "HEAD", base)
	if fork == "" {
		return "", nil, nil
	}
	show := func(path string) []byte {
		rel, _ := filepath.Rel(top, path)
		cmd := exec.Command("git", "show", fork+":"+filepath.ToSlash(rel))
		cmd.Dir = top
		out, err := cmd.Output()
		if err != nil {
			return nil
		}
		return out
	}
	cmd := exec.Command("git", "diff", "-U0", "--no-color", "--no-ext-diff", "--no-renames", fork, "--", "*.go")
	cmd.Dir = top
	out, _ := cmd.Output()
	changed := parseDiff(top, string(out))
	for _, f := range strings.Split(git("ls-files", "--others", "--exclude-standard", "--full-name", "--", "*.go"), "\n") {
		if f != "" {
			changed[filepath.Join(top, f)] = [][2]int{{1, 1 << 30}}
		}
	}
	return base, show, changed
}

// parseDiff reads `git diff -U0` output into the new-side line ranges per file.
// A pure deletion counts as a change to the line it happened at; a deleted
// file is listed with no lines.
func parseDiff(top, diff string) map[string][][2]int {
	changed := map[string][][2]int{}
	file, old := "", ""
	for _, line := range strings.Split(diff, "\n") {
		switch {
		case strings.HasPrefix(line, "--- "):
			old = ""
			if p, ok := strings.CutPrefix(line, "--- a/"); ok {
				old = p
			}
		case strings.HasPrefix(line, "+++ "):
			file = ""
			if p, ok := strings.CutPrefix(line, "+++ b/"); ok {
				file = filepath.Join(top, p)
			} else if old != "" {
				changed[filepath.Join(top, old)] = nil
			}
		case strings.HasPrefix(line, "@@ ") && file != "":
			// @@ -a,b +c,d @@
			fields := strings.Fields(line)
			if len(fields) < 3 {
				continue
			}
			start, count, _ := strings.Cut(strings.TrimPrefix(fields[2], "+"), ",")
			from, _ := strconv.Atoi(start)
			n := 1
			if count != "" {
				n, _ = strconv.Atoi(count)
			}
			to := from + n - 1
			if n == 0 {
				to = from
			}
			changed[file] = append(changed[file], [2]int{from, to})
		}
	}
	return changed
}
