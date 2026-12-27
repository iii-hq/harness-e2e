package main

import (
	"context"
	"encoding/json"
	"log"
	"path/filepath"
	"os"
	"time"

	iii "github.com/iii-hq/iii/sdk/packages/go/iii"
)

func (m *Manager) handleEvalInstant(ctx context.Context, raw json.RawMessage) any {
	m2, verr := validateObject(raw, []string{"space", "query", "time"}, []string{"space", "query", "time"})
	if verr != nil {
		return verr.result()
	}
	space, ok := rawString(m2["space"])
	if !ok || !spaceRe.MatchString(space) {
		return invalidArg("invalid space").result()
	}
	query, ok := rawString(m2["query"])
	if !ok {
		return invalidArg("invalid query").result()
	}
	timeStr, ok := rawString(m2["time"])
	if !ok {
		return invalidArg("invalid time").result()
	}
	ts, ok := parseTimeStrict(timeStr)
	if !ok {
		return invalidArg("invalid time").result()
	}
	m.mu.Lock()
	defer m.mu.Unlock()
	sp, aerr := m.getSpaceLocked(space)
	if aerr != nil {
		return aerr.result()
	}
	return sp.evalInstant(ctx, query, ts)
}

func (m *Manager) handleEvalRange(ctx context.Context, raw json.RawMessage) any {
	m2, verr := validateObject(raw, []string{"space", "query", "start", "end", "step"}, []string{"space", "query", "start", "end", "step"})
	if verr != nil {
		return verr.result()
	}
	space, ok := rawString(m2["space"])
	if !ok || !spaceRe.MatchString(space) {
		return invalidArg("invalid space").result()
	}
	query, ok := rawString(m2["query"])
	if !ok {
		return invalidArg("invalid query").result()
	}
	startStr, ok := rawString(m2["start"])
	if !ok {
		return invalidArg("invalid start").result()
	}
	endStr, ok := rawString(m2["end"])
	if !ok {
		return invalidArg("invalid end").result()
	}
	start, ok := parseTimeStrict(startStr)
	if !ok {
		return invalidArg("invalid start").result()
	}
	end, ok := parseTimeStrict(endStr)
	if !ok {
		return invalidArg("invalid end").result()
	}
	step, ok := rawInteger(m2["step"])
	if !ok || step < 1 {
		return invalidArg("invalid step").result()
	}
	m.mu.Lock()
	defer m.mu.Unlock()
	sp, aerr := m.getSpaceLocked(space)
	if aerr != nil {
		return aerr.result()
	}
	return sp.evalRange(ctx, query, start, end.Truncate(time.Second), time.Duration(step)*time.Second)
}

func resolveBaseDir() string {
	wd, err := os.Getwd()
	if err != nil {
		wd = "."
	}
	if _, err := os.Stat(filepath.Join(wd, "go.mod")); err == nil {
		return wd
	}
	if exe, err := os.Executable(); err == nil {
		dir := filepath.Dir(exe)
		for i := 0; i < 3; i++ {
			if _, err := os.Stat(filepath.Join(dir, "go.mod")); err == nil {
				if _, err := os.Stat(filepath.Join(dir, "iii.worker.yaml")); err == nil {
					return dir
				}
			}
			dir = filepath.Dir(dir)
		}
	}
	return wd
}

func main() {
	wd := resolveBaseDir()
	client := iii.RegisterWorker("",
		iii.WithName("lookout-metrics"),
		iii.WithDescription("Lookout metrics worker: Prometheus sample ingestion, PromQL queries, series lookup and rule evaluation."),
	)
	mgr := newManager(client, wd)

	reg := func(id string, fn func(context.Context, json.RawMessage) any) {
		_, err := client.RegisterFunction(id, func(ctx context.Context, data json.RawMessage) (any, error) {
			defer func() {
				if r := recover(); r != nil {
					log.Printf("panic in %s: %v", id, r)
				}
			}()
			return fn(ctx, data), nil
		})
		if err != nil {
			log.Fatalf("register %s: %v", id, err)
		}
	}

	reg("lookout::write_samples", mgr.handleWriteSamples)
	reg("lookout::eval_instant", mgr.handleEvalInstant)
	reg("lookout::eval_range", mgr.handleEvalRange)
	reg("lookout::find_series", mgr.handleFindSeries)
	reg("lookout::list_label_values", mgr.handleListLabelValues)
	reg("lookout::load_rules", mgr.handleLoadRules)
	reg("lookout::run_rules", mgr.handleRunRules)

	if err := client.Connect(context.Background()); err != nil {
		log.Fatalf("connect: %v", err)
	}
	log.Printf("lookout-metrics connected, data dir %s", wd)
	select {}
}
