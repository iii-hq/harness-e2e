package main

import (
	"context"
	"encoding/json"
	"log"
	"os"

	iii "github.com/iii-hq/iii/sdk/packages/go/iii"
)

func main() {
	client := iii.RegisterWorker(os.Getenv("III_URL"))
	if _, err := client.RegisterFunction("hello::go", func(context.Context, json.RawMessage) (any, error) {
		return map[string]bool{"ok": true}, nil
	}); err != nil {
		log.Fatal(err)
	}
	select {}
}
