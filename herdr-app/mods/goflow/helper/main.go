// goflow prints the call flow of the Go module containing <dir> as JSON: every
// module func with what it calls in the order it runs (module funcs and the
// effects: db, net, fs, …), the entry points, and what the branch changed.
// The goflow Herdr mod walks it a column per func.
package main

import (
	"encoding/json"
	"fmt"
	"go/ast"
	"go/token"
	"go/types"
	"os"
	"path/filepath"
	"sort"
	"strings"

	"golang.org/x/tools/go/packages"
)

// Call is a module func a body calls (To), or an effect it causes (Label, Effect).
type Call struct {
	To     string `json:"to,omitempty"`
	Label  string `json:"label,omitempty"`
	Effect string `json:"effect,omitempty"`
	Line   int    `json:"line"`
	Kind   string `json:"kind"`           // call, go, defer, ref (passed as a value), impl
	Cond   string `json:"cond,omitempty"` // innermost block it sits in: err, if, loop
	end    token.Pos
}

type Func struct {
	Name      string   `json:"name"` // pkg.(*Recv).Name
	File      string   `json:"file"` // relative to Root
	Line      int      `json:"line"`
	Doc       string   `json:"doc,omitempty"`   // first sentence
	Iface     bool     `json:"iface,omitempty"` // an interface method: calls are its impls
	Calls     []Call   `json:"calls"`
	Effects   []string `json:"effects"` // its own
	Reach     []string `json:"reach"`   // its own and every callee's, transitively
	Changed   bool     `json:"changed,omitempty"`
	ToChanged bool     `json:"toChanged,omitempty"` // it or a callee, transitively, changed
	path      string   // absolute file
	from, to  int      // lines, doc comment to end
}

// Entry is where control comes in: a main, a func handed to outside code
// (an HTTP handler, a callback; Via is who takes it), or a goroutine.
type Entry struct {
	To   string `json:"to"`
	Kind string `json:"kind"` // main, callback, go
	Via  string `json:"via,omitempty"`
}

type Out struct {
	Root    string           `json:"root"`
	Base    string           `json:"base"` // what Changed compares against; empty outside git
	Entries []Entry          `json:"entries"`
	Funcs   map[string]*Func `json:"funcs"`
}

func main() {
	if len(os.Args) != 2 {
		fmt.Fprintln(os.Stderr, "usage: goflow <dir>")
		os.Exit(2)
	}
	out, err := run(os.Args[1])
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	if err := json.NewEncoder(os.Stdout).Encode(out); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

func findRoot(dir string) (string, error) {
	dir, err := filepath.Abs(dir)
	if err != nil {
		return "", err
	}
	for d := dir; ; d = filepath.Dir(d) {
		if _, err := os.Stat(filepath.Join(d, "go.mod")); err == nil {
			return d, nil
		}
		if filepath.Dir(d) == d {
			return "", fmt.Errorf("no go.mod at or above %s", dir)
		}
	}
}

// flow is one run's state: the loaded module and what's been found so far.
type flow struct {
	root, mod string
	fset      *token.FileSet
	out       *Out
	named     []*types.Named // the module's concrete types, for interface impls
	entries   map[Entry]bool
}

func run(dir string) (*Out, error) {
	root, err := findRoot(dir)
	if err != nil {
		return nil, err
	}
	cfg := &packages.Config{
		Mode: packages.NeedName | packages.NeedFiles | packages.NeedSyntax |
			packages.NeedTypes | packages.NeedTypesInfo | packages.NeedModule,
		Dir: root,
	}
	pkgs, err := packages.Load(cfg, "./...")
	if err != nil {
		return nil, err
	}
	if len(pkgs) == 0 || pkgs[0].Module == nil {
		return nil, fmt.Errorf("no packages in %s", root)
	}
	fl := &flow{root: root, mod: pkgs[0].Module.Path, fset: pkgs[0].Fset,
		out: &Out{Root: root, Entries: []Entry{}, Funcs: map[string]*Func{}}, entries: map[Entry]bool{}}
	for _, p := range pkgs {
		// A broken package still shows what parsed; its errors are the IDE's job.
		if p.Types == nil {
			continue
		}
		for _, n := range p.Types.Scope().Names() {
			if tn, ok := p.Types.Scope().Lookup(n).(*types.TypeName); ok && !tn.IsAlias() {
				if t, ok := tn.Type().(*types.Named); ok && !types.IsInterface(t) {
					fl.named = append(fl.named, t)
				}
			}
		}
	}
	var mains []Entry
	for _, p := range pkgs {
		if p.TypesInfo == nil {
			continue
		}
		for _, file := range p.Syntax {
			if strings.HasSuffix(fl.fset.Position(file.Pos()).Filename, "_test.go") {
				continue
			}
			for _, decl := range file.Decls {
				d, ok := decl.(*ast.FuncDecl)
				if !ok || d.Body == nil {
					continue
				}
				f, ok := p.TypesInfo.Defs[d.Name].(*types.Func)
				if !ok {
					continue
				}
				id := fl.add(f)
				fn := fl.out.Funcs[id]
				fn.Doc = firstSentence(d.Doc.Text())
				fn.to = fl.fset.Position(d.End()).Line
				fn.from = fn.Line
				if d.Doc != nil { // a changed doc comment is a change to the func
					fn.from = fl.fset.Position(d.Doc.Pos()).Line
				}
				if p.Name == "main" && f.Name() == "main" && d.Recv == nil {
					rel, _ := filepath.Rel(root, filepath.Dir(fn.path))
					fn.Name = "main " + filepath.ToSlash(rel)
					mains = append(mains, Entry{To: id, Kind: "main"})
				}
				fn.Calls, fn.Effects = fl.calls(d.Body, p.TypesInfo)
			}
		}
	}
	sort.Slice(mains, func(i, j int) bool { return fl.out.Funcs[mains[i].To].Name < fl.out.Funcs[mains[j].To].Name })
	fl.out.Entries = append(mains, fl.out.Entries...)
	fl.out.Base = fl.markChanged()
	fl.reach()
	return fl.out, nil
}

func (fl *flow) inMod(f *types.Func) bool {
	return f.Pkg() != nil && (f.Pkg().Path() == fl.mod || strings.HasPrefix(f.Pkg().Path(), fl.mod+"/"))
}

func (fl *flow) pos(p token.Pos) (string, int) {
	at := fl.fset.Position(p)
	return at.Filename, at.Line
}

func (fl *flow) entry(e Entry) {
	if !fl.entries[e] {
		fl.entries[e] = true
		fl.out.Entries = append(fl.out.Entries, e)
	}
}

// add registers a module func once; an interface method gets its impls as calls.
func (fl *flow) add(f *types.Func) string {
	id := f.FullName()
	if fl.out.Funcs[id] != nil {
		return id
	}
	path, line := fl.pos(f.Pos())
	rel, _ := filepath.Rel(fl.root, path)
	fn := &Func{Name: short(f), File: rel, Line: line, Calls: []Call{}, Effects: []string{}, path: path, from: line, to: line}
	fl.out.Funcs[id] = fn
	sig := f.Type().(*types.Signature)
	if sig.Recv() == nil {
		return id
	}
	iface, ok := sig.Recv().Type().Underlying().(*types.Interface)
	if !ok {
		return id
	}
	fn.Iface = true
	for _, t := range fl.named {
		if !types.Implements(t, iface) && !types.Implements(types.NewPointer(t), iface) {
			continue
		}
		obj, _, _ := types.LookupFieldOrMethod(types.NewPointer(t), true, f.Pkg(), f.Name())
		if m, ok := obj.(*types.Func); ok && fl.inMod(m) {
			_, l := fl.pos(m.Pos())
			fn.Calls = append(fn.Calls, Call{To: fl.add(m), Line: l, Kind: "impl"})
		}
	}
	return id
}

// calls lists what a body calls in the module, passes on as values, and the
// effects it causes (closures included), in the order they finish: `a(b())`
// lists b, then a. Also returns the body's own effects.
func (fl *flow) calls(body *ast.BlockStmt, info *types.Info) ([]Call, []string) {
	kind := map[*ast.Ident]string{} // callee idents: call, go or defer
	out := []Call{}
	own := map[string]bool{}
	var stack []ast.Node
	at := func(n ast.Node) (int, string) {
		_, line := fl.pos(n.Pos())
		return line, cond(stack, info)
	}
	effect := func(n ast.Node, label, e string) {
		line, c := at(n)
		out = append(out, Call{Label: label, Effect: e, Line: line, Kind: "call", Cond: c, end: n.End()})
		own[e] = true
	}
	ast.Inspect(body, func(n ast.Node) bool {
		if n == nil {
			stack = stack[:len(stack)-1]
			return true
		}
		stack = append(stack, n)
		switch n := n.(type) {
		case *ast.GoStmt:
			markCall(n.Call, "go", kind)
		case *ast.DeferStmt:
			markCall(n.Call, "defer", kind)
		case *ast.CallExpr:
			markCall(n, "call", kind)
			f := callee(n, info)
			if f == nil {
				if id, ok := ast.Unparen(n.Fun).(*ast.Ident); ok && id.Name == "panic" {
					if _, ok := info.Uses[id].(*types.Builtin); ok {
						effect(n, "panic", "exit")
					}
				}
				return true
			}
			if fl.inMod(f) {
				return true
			}
			if e := effectOf(f); e != "" {
				effect(n, short(f), e)
			}
			// Module funcs handed to outside code are entry points: handlers, callbacks.
			for _, a := range n.Args {
				if g := callee(&ast.CallExpr{Fun: a}, info); g != nil && fl.inMod(g) {
					fl.entry(Entry{To: fl.add(g), Kind: "callback", Via: short(f)})
				}
			}
		case *ast.SendStmt:
			effect(n, types.ExprString(n.Chan)+" <-", "chan")
		case *ast.UnaryExpr:
			if n.Op == token.ARROW {
				effect(n, "<-"+types.ExprString(n.X), "chan")
			}
		case *ast.RangeStmt:
			// A named channel only: `range time.Tick(…)` is a timer, not a hand-off.
			if _, call := n.X.(*ast.CallExpr); call {
				return true
			}
			if _, ok := info.TypeOf(n.X).Underlying().(*types.Chan); ok {
				effect(n.X, "range "+types.ExprString(n.X), "chan")
			}
		case *ast.Ident:
			f, ok := info.Uses[n].(*types.Func)
			if !ok || !fl.inMod(f) {
				return true
			}
			k := kind[n]
			if k == "" {
				k = "ref"
			}
			line, c := at(n)
			id := fl.add(f)
			if k == "go" {
				fl.entry(Entry{To: id, Kind: "go"})
			}
			out = append(out, Call{To: id, Line: line, Kind: k, Cond: c, end: n.End()})
		}
		return true
	})
	// A call's end is its closing paren, kept on the callee ident's entry.
	sort.SliceStable(out, func(i, j int) bool { return out[i].end < out[j].end })
	return out, keys(own)
}

// cond is the innermost block the top of stack sits in: the body of an
// `if err != nil` (err), another if/else/switch/select (if), or a loop. An
// if's init and condition run unconditionally, so they don't count.
func cond(stack []ast.Node, info *types.Info) string {
	for i := len(stack) - 2; i >= 0; i-- {
		child := stack[i+1]
		switch s := stack[i].(type) {
		case *ast.IfStmt:
			if child == s.Body && isErrCheck(s.Cond, info) {
				return "err"
			}
			if child == s.Body || child == s.Else {
				return "if"
			}
		case *ast.SwitchStmt, *ast.TypeSwitchStmt, *ast.SelectStmt:
			if _, ok := child.(*ast.BlockStmt); ok {
				return "if"
			}
		case *ast.ForStmt:
			if child == s.Body {
				return "loop"
			}
		case *ast.RangeStmt:
			if child == s.Body {
				return "loop"
			}
		case *ast.FuncLit:
			return "" // a closure runs whenever it's called
		}
	}
	return ""
}

var errType = types.Universe.Lookup("error").Type()

// isErrCheck: `x != nil` with x an error.
func isErrCheck(e ast.Expr, info *types.Info) bool {
	b, ok := ast.Unparen(e).(*ast.BinaryExpr)
	if !ok || b.Op != token.NEQ {
		return false
	}
	for _, x := range []ast.Expr{b.X, b.Y} {
		if t := info.TypeOf(x); t != nil && types.Identical(t, errType) {
			return true
		}
	}
	return false
}

// callIdent is the ident a call goes to: f(), x.f(), f[T]().
func callIdent(c *ast.CallExpr) *ast.Ident {
	fn := ast.Unparen(c.Fun)
	switch x := fn.(type) {
	case *ast.IndexExpr:
		fn = x.X
	case *ast.IndexListExpr:
		fn = x.X
	}
	switch x := fn.(type) {
	case *ast.Ident:
		return x
	case *ast.SelectorExpr:
		return x.Sel
	}
	return nil
}

func callee(c *ast.CallExpr, info *types.Info) *types.Func {
	if id := callIdent(c); id != nil {
		f, _ := info.Uses[id].(*types.Func)
		return f
	}
	return nil
}

// markCall tags the ident a call goes to, first tag wins so go/defer survive
// the CallExpr visit that follows them.
func markCall(c *ast.CallExpr, k string, kind map[*ast.Ident]string) {
	if id := callIdent(c); id != nil && kind[id] == "" {
		kind[id] = k
	}
}

// reach fills Reach (effects, transitively) and ToChanged, to a fixed point:
// call graphs have cycles.
func (fl *flow) reach() {
	sets := map[string]map[string]bool{}
	for id, f := range fl.out.Funcs {
		sets[id] = map[string]bool{}
		for _, e := range f.Effects {
			sets[id][e] = true
		}
		f.ToChanged = f.Changed
	}
	for more := true; more; {
		more = false
		for id, f := range fl.out.Funcs {
			for _, c := range f.Calls {
				if c.To == "" {
					continue
				}
				for e := range sets[c.To] {
					if !sets[id][e] {
						sets[id][e], more = true, true
					}
				}
				if fl.out.Funcs[c.To].ToChanged && !f.ToChanged {
					f.ToChanged, more = true, true
				}
			}
		}
	}
	for id, f := range fl.out.Funcs {
		f.Reach = keys(sets[id])
	}
}

// markChanged sets Changed on funcs whose lines (doc to end) the branch touched.
func (fl *flow) markChanged() string {
	base, _, changed := changes(fl.root)
	for _, f := range fl.out.Funcs {
		for _, c := range changed[f.path] {
			if c[0] <= f.to && c[1] >= f.from {
				f.Changed = true
				break
			}
		}
	}
	return base
}

func keys(m map[string]bool) []string {
	s := []string{}
	for k := range m {
		s = append(s, k)
	}
	sort.Strings(s)
	return s
}

func firstSentence(doc string) string {
	doc = strings.Join(strings.Fields(doc), " ")
	if i := strings.Index(doc, ". "); i >= 0 {
		return doc[:i+1]
	}
	return doc
}

// short is pkg.Name, pkg.Recv.Name or pkg.(*Recv).Name.
func short(f *types.Func) string {
	sig := f.Type().(*types.Signature)
	name := ""
	if f.Pkg() != nil {
		name = f.Pkg().Name() + "."
	}
	if r := sig.Recv(); r != nil {
		t := r.Type()
		ptr := false
		if p, ok := t.(*types.Pointer); ok {
			t, ptr = p.Elem(), true
		}
		recv := types.TypeString(t, func(*types.Package) string { return "" })
		if i := strings.IndexByte(recv, '['); i >= 0 {
			recv = recv[:i]
		}
		if ptr {
			recv = "(*" + recv + ")"
		}
		name += recv + "."
	}
	return name + f.Name()
}
