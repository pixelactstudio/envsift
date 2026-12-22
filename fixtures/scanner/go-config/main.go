package main

import (
	"log"
	"os"
	"time"

	"github.com/caarlos0/env/v11"
)

type Database struct {
	Host     string `env:"HOST" envDefault:"localhost"` // reads: DB_HOST, REPLICA_HOST
	Password string `env:"PASSWORD,required"`           // reads: DB_PASSWORD, REPLICA_PASSWORD
}

type Config struct {
	Port    int           `env:"PORT" envDefault:"8080" json:"port"` // reads: PORT
	Tokens  []string      `env:"API_TOKENS" envSeparator:","`        // reads: API_TOKENS
	Timeout time.Duration `env:"-"`
	Name    string        `json:"env" yaml:"NAME"`

	Main    Database  `envPrefix:"DB_"`
	Replica *Database `envPrefix:"REPLICA_"`

	Redis struct {
		URL string `env:"URL"` // reads: REDIS_URL
	} `envPrefix:"REDIS_"`
}

func main() {
	var cfg Config
	if err := env.Parse(&cfg); err != nil {
		log.Fatal(err)
	}
	flags := []struct{ name, env string }{
		{name: "debug", env: "NOT_A_TAG"},
	}
	log.Println(os.Getenv("LOG_LEVEL"), flags) // reads: LOG_LEVEL
}
