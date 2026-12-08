package main

import (
	"log"
	"net/http"
	"os"

	"github.com/joho/godotenv"
)

func main() {
	_ = godotenv.Load()
	addr := os.Getenv("LISTEN_ADDR")
	if token, ok := os.LookupEnv("API_TOKEN"); ok {
		log.Printf("token set (%d chars)", len(token))
	}
	log.Fatal(http.ListenAndServe(addr, nil))
}
