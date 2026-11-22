package server

import (
	"encoding/json"
	"errors"
	"log"
	"net/http"
	"time"

	"example.com/shop/audit"
	"example.com/shop/config"
	"example.com/shop/payments"
	"example.com/shop/store"
)

type Server struct {
	cfg    config.Config
	db     store.Store
	orders chan<- store.Order
}

func New(cfg config.Config, db store.Store, orders chan<- store.Order) *Server {
	return &Server{cfg: cfg, db: db, orders: orders}
}

// Run serves the shop's routes on the configured address.
func (s *Server) Run() error {
	http.HandleFunc("POST /orders", s.handleOrder)
	http.HandleFunc("GET /health", health)
	go s.tick()
	return http.ListenAndServe(s.cfg.Addr, nil)
}

// handleOrder takes POST /orders: validates, charges, saves, audits and queues a mail.
func (s *Server) handleOrder(w http.ResponseWriter, r *http.Request) {
	o, err := decode(r)
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadRequest)
		return
	}
	if err := validate(o); err != nil {
		http.Error(w, err.Error(), http.StatusBadRequest)
		return
	}
	if err := payments.Charge(s.cfg.PayURL, o); err != nil {
		s.fail(w, o, err)
		return
	}
	if err := s.db.Save(o); err != nil {
		s.fail(w, o, err)
		return
	}
	audit.Write(s.cfg.AuditLog, "order "+o.ID)
	s.orders <- o
	w.WriteHeader(http.StatusCreated)
}

func decode(r *http.Request) (store.Order, error) {
	var o store.Order
	return o, json.NewDecoder(r.Body).Decode(&o)
}

func validate(o store.Order) error {
	if o.ID == "" || o.Amount <= 0 {
		return errors.New("id and a positive amount are required")
	}
	return nil
}

// fail logs the failure to the audit log and answers 502.
func (s *Server) fail(w http.ResponseWriter, o store.Order, err error) {
	audit.Write(s.cfg.AuditLog, "failed "+o.ID+": "+err.Error())
	http.Error(w, err.Error(), http.StatusBadGateway)
}

func health(w http.ResponseWriter, _ *http.Request) { w.Write([]byte("ok")) }

func (s *Server) tick() {
	for range time.Tick(time.Minute) {
		log.Println("alive")
	}
}
