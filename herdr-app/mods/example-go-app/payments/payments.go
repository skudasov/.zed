package payments

import (
	"bytes"
	"encoding/json"
	"fmt"
	"net/http"

	"example.com/shop/store"
)

// Charge asks the payment provider at url to charge the order's amount.
func Charge(url string, o store.Order) error {
	body, err := json.Marshal(map[string]any{"id": o.ID, "amount": o.Amount})
	if err != nil {
		return err
	}
	resp, err := http.Post(url, "application/json", bytes.NewReader(body))
	if err != nil {
		return fmt.Errorf("charge %s: %w", o.ID, err)
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		return declined(o, resp.StatusCode)
	}
	return nil
}

func declined(o store.Order, code int) error {
	return fmt.Errorf("charge %s declined: %d", o.ID, code)
}
