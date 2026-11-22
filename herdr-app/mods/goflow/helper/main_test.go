package main

import (
	"reflect"
	"testing"
)

// The example app is the fixture: entry points, calls in run order with their
// kind and branch, effects and what reaches them, interface impls.
func TestExampleApp(t *testing.T) {
	out, err := run("../../example-go-app/server")
	if err != nil {
		t.Fatal(err)
	}
	name := func(id string) string {
		f := out.Funcs[id]
		if f == nil {
			t.Fatalf("no func %s", id)
		}
		return f.Name
	}
	var entries []string
	for _, e := range out.Entries {
		entries = append(entries, e.Kind+" "+name(e.To)+" "+e.Via)
	}
	if want := []string{
		"main main . ", "main main cmd/worker ",
		"callback server.(*Server).handleOrder http.HandleFunc", "callback server.health http.HandleFunc",
		"go server.(*Server).tick ", "go queue.Drain ",
	}; !reflect.DeepEqual(entries, want) {
		t.Errorf("entries:\n got %q\nwant %q", entries, want)
	}
	flow := func(id string) []string {
		var s []string
		for _, c := range out.Funcs[id].Calls {
			to := c.Label + " [" + c.Effect + "]"
			if c.To != "" {
				to = name(c.To)
			}
			s = append(s, c.Cond+" "+c.Kind+" "+to)
		}
		return s
	}
	for id, want := range map[string][]string{
		"example.com/shop.main": {
			" call config.Load", " call store.Open", "err call log.Fatal [exit]", " defer store.Store.Close",
			" go queue.Drain", " call server.New", " call server.(*Server).Run", "err call log.Fatal [exit]",
		},
		"(*example.com/shop/server.Server).handleOrder": {
			" call server.decode", " call server.validate", " call payments.Charge", "err call server.(*Server).fail",
			" call store.Store.Save", "err call server.(*Server).fail", " call audit.Write", " call s.orders <- [chan]",
		},
		"(example.com/shop/store.Store).Save": {" impl store.(*memStore).Save", " impl store.(*sqlStore).Save"},
		"example.com/shop/payments.Charge":    {" call http.Post [net]", "if call payments.declined"},
		"example.com/shop/cmd/worker.main":    {" call config.Load", "loop call queue.Take", "err call log.Fatal [exit]", "loop call mail.Send"},
	} {
		if got := flow(id); !reflect.DeepEqual(got, want) {
			t.Errorf("%s:\n got %q\nwant %q", id, got, want)
		}
	}
	if got, want := out.Funcs["(*example.com/shop/server.Server).handleOrder"].Reach, []string{"chan", "db", "fs", "net"}; !reflect.DeepEqual(got, want) {
		t.Errorf("handleOrder reach = %v, want %v", got, want)
	}
	if got := out.Funcs["example.com/shop/server.validate"].Reach; len(got) != 0 {
		t.Errorf("validate reach = %v, want none", got)
	}
}
