package config

import "os"

type Config struct {
	Addr     string
	DSN      string // empty: keep orders in memory
	PayURL   string
	AuditLog string
	QueueDir string
}

// Load reads the config from the environment, with defaults.
func Load() Config {
	return Config{
		Addr:     env("ADDR", ":8080"),
		DSN:      env("DSN", ""),
		PayURL:   env("PAY_URL", "https://pay.example.com/charge"),
		AuditLog: env("AUDIT_LOG", "audit.log"),
		QueueDir: env("QUEUE_DIR", "queue"),
	}
}

func env(key, def string) string {
	if v := os.Getenv(key); v != "" {
		return v
	}
	return def
}
