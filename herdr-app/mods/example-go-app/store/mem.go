package store

import "sync"

type memStore struct {
	mu     sync.Mutex
	orders map[string]Order
}

func NewMem() Store { return &memStore{orders: map[string]Order{}} }

func (m *memStore) Save(o Order) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	if _, ok := m.orders[o.ID]; ok {
		return ErrExists
	}
	m.orders[o.ID] = o
	return nil
}

func (m *memStore) Close() error { return nil }
