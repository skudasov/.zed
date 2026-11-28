// Unified diff lines → rows. Row: { head } for hunk headers and messages,
// else { kind: "-" | "+" | " ", o, n, text } with the old/new line number
// (o is absent on "+", n on "-").
export function parseDiff(lines) {
  const rows = [];
  let o = 0,
    n = 0;
  for (const line of lines) {
    const m = /^@@ -(\d+)(?:,\d+)? \+(\d+)/.exec(line);
    if (m) {
      o = +m[1];
      n = +m[2];
      rows.push({ head: line });
      continue;
    }
    const kind = line[0],
      text = line.slice(1);
    if (kind === "-") rows.push({ kind, o: o++, text });
    else if (kind === "+") rows.push({ kind, n: n++, text });
    else if (kind === " ") rows.push({ kind, o: o++, n: n++, text });
    // "\ No newline at end of file" is dropped; anything else is a message.
    else if (kind !== "\\") rows.push({ head: line });
  }
  return rows;
}

// Where a note sits: the new line for "+" and context, the old line for "-".
export const anchor = (r) => (r.kind === "-" ? { side: "old", line: r.o } : { side: "new", line: r.n });
