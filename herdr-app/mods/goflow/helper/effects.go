package main

import (
	"go/types"
	"strings"
)

// effects: where a func touches the world, by the external func it calls.
// Key: package path (or path prefix ending in "/"); value: func or method
// name → effect, "*" for every name in the package.
var effects = map[string]map[string]string{
	"net/http": {"Get": "net", "Post": "net", "PostForm": "net", "Head": "net", "Do": "net",
		"ListenAndServe": "serve", "ListenAndServeTLS": "serve", "Serve": "serve", "ServeTLS": "serve"},
	"net":                    {"Dial": "net", "DialTimeout": "net", "Listen": "serve"},
	"google.golang.org/grpc": {"*": "net"},
	"database/sql":           {"*": "db"},
	"gorm.io/":               {"*": "db"},
	"github.com/jackc/":      {"*": "db"},
	"github.com/lib/pq":      {"*": "db"},
	"github.com/redis/":      {"*": "db"},
	"go.mongodb.org/":        {"*": "db"},
	"os": {"Open": "fs", "OpenFile": "fs", "Create": "fs", "ReadFile": "fs", "WriteFile": "fs",
		"Remove": "fs", "RemoveAll": "fs", "Mkdir": "fs", "MkdirAll": "fs", "ReadDir": "fs", "Rename": "fs",
		"Getenv": "env", "LookupEnv": "env", "Environ": "env", "Exit": "exit"},
	"io/ioutil": {"*": "fs"},
	"os/exec":   {"*": "exec"},
	"flag":      {"*": "env"},
	"log":       {"Fatal": "exit", "Fatalf": "exit", "Fatalln": "exit", "Panic": "exit", "Panicf": "exit", "Panicln": "exit"},
}

// effectOf is the effect of calling f, "" for none.
func effectOf(f *types.Func) string {
	if f.Pkg() == nil {
		return ""
	}
	path := f.Pkg().Path()
	for p, names := range effects {
		if path == p || strings.HasSuffix(p, "/") && strings.HasPrefix(path, p) {
			if e := names[f.Name()]; e != "" {
				return e
			}
			return names["*"]
		}
	}
	return ""
}
