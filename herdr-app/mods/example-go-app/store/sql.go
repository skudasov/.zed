package store

import "database/sql"

// No driver is imported: the example compiles, a DSN fails at Open.
type sqlStore struct{ db *sql.DB }

func openSQL(dsn string) (Store, error) {
	db, err := sql.Open("postgres", dsn)
	if err != nil {
		return nil, err
	}
	return &sqlStore{db: db}, nil
}

// Save inserts the order; a duplicate ID is ErrExists.
func (s *sqlStore) Save(o Order) error {
	_, err := s.db.Exec(`INSERT INTO orders (id, item, email, amount) VALUES ($1, $2, $3, $4)`, o.ID, o.Item, o.Email, o.Amount)
	if err != nil {
		return wrap(err)
	}
	return nil
}

func (s *sqlStore) Close() error { return s.db.Close() }

func wrap(err error) error {
	if err.Error() == "duplicate key" {
		return ErrExists
	}
	return err
}
