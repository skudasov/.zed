package queue

import (
	"encoding/json"
	"log"
	"os"
	"path/filepath"

	"example.com/shop/store"
)

// Drain writes each order from the channel to dir as a mail job, until it closes.
func Drain(orders <-chan store.Order, dir string) {
	for o := range orders {
		if err := put(dir, o); err != nil {
			log.Printf("queue %s: %v", o.ID, err)
		}
	}
}

func put(dir string, o store.Order) error {
	b, err := json.Marshal(o)
	if err != nil {
		return err
	}
	return os.WriteFile(filepath.Join(dir, o.ID+".json"), b, 0o644)
}

// Take reads and removes every job in dir.
func Take(dir string) ([]store.Order, error) {
	names, err := os.ReadDir(dir)
	if err != nil {
		return nil, err
	}
	var out []store.Order
	for _, n := range names {
		p := filepath.Join(dir, n.Name())
		b, err := os.ReadFile(p)
		if err != nil {
			return nil, err
		}
		var o store.Order
		if err := json.Unmarshal(b, &o); err != nil {
			return nil, err
		}
		out = append(out, o)
		os.Remove(p)
	}
	return out, nil
}
