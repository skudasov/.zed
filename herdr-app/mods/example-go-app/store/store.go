package store

import "errors"

type Order struct {
	ID     string
	Item   string
	Email  string
	Amount int
}

var ErrExists = errors.New("order exists")

// Store is where orders are kept: memory or SQL.
type Store interface {
	Save(o Order) error
	Close() error
}

// Open picks the store: SQL when a DSN is set, memory otherwise.
func Open(dsn string) (Store, error) {
	if dsn == "" {
		return NewMem(), nil
	}
	return openSQL(dsn)
}
