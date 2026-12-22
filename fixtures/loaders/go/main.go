// Reads every case with godotenv: `go run . cases.json`.
// Prints { loader: [variables of each case] }.
package main

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strings"

	"github.com/joho/godotenv"
)

type testCase struct {
	Files map[string]string
	Shell map[string]string
}

func read(test testCase) map[string]string {
	folder, err := os.MkdirTemp("", "loaders-")
	if err != nil {
		panic(err)
	}
	defer os.RemoveAll(folder)
	os.Clearenv()
	for name, value := range test.Shell {
		os.Setenv(name, value)
	}
	paths := []string{}
	for file, text := range test.Files {
		path := filepath.Join(folder, file)
		if err := os.WriteFile(path, []byte(text), 0o600); err != nil {
			panic(err)
		}
		paths = append(paths, path)
	}
	// `.env.local` before `.env`: the first file wins.
	sort.Sort(sort.Reverse(sort.StringSlice(paths)))
	if godotenv.Load(paths...) != nil {
		return nil
	}
	values := map[string]string{}
	for _, line := range os.Environ() {
		name, value, _ := strings.Cut(line, "=")
		values[name] = value
	}
	return values
}

func main() {
	text, err := os.ReadFile(os.Args[1])
	if err != nil {
		panic(err)
	}
	var cases []testCase
	if err := json.Unmarshal(text, &cases); err != nil {
		panic(err)
	}
	found := []map[string]string{}
	for _, test := range cases {
		found = append(found, read(test))
	}
	out, err := json.Marshal(map[string]any{"godotenv": found})
	if err != nil {
		panic(err)
	}
	fmt.Println(string(out))
}
