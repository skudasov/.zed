// A small order shop: the goflow mod's example and its helper's test fixture.
// The shop takes orders over HTTP, charges them, stores them and queues a mail;
// cmd/worker sends the queued mails.
package main

import (
	"log"

	"example.com/shop/config"
	"example.com/shop/queue"
	"example.com/shop/server"
	"example.com/shop/store"
)

// main wires config, store and queue into the HTTP server and serves.
func main() {
	cfg := config.Load()
	db, err := store.Open(cfg.DSN)
	if err != nil {
		log.Fatal(err)
	}
	defer db.Close()
	orders := make(chan store.Order, 16)
	go queue.Drain(orders, cfg.QueueDir)
	srv := server.New(cfg, db, orders)
	if err := srv.Run(); err != nil {
		log.Fatal(err)
	}
}
