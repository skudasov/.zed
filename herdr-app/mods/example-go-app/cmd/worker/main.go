// worker sends the mails the shop queued.
package main

import (
	"log"
	"time"

	"example.com/shop/config"
	"example.com/shop/mail"
	"example.com/shop/queue"
)

// main polls the queue dir every few seconds and mails each order.
func main() {
	cfg := config.Load()
	for range time.Tick(5 * time.Second) {
		orders, err := queue.Take(cfg.QueueDir)
		if err != nil {
			log.Fatal(err)
		}
		for _, o := range orders {
			if err := mail.Send(o); err != nil {
				log.Printf("mail %s: %v", o.ID, err)
			}
		}
	}
}
