package main

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"os"
	"path/filepath"
	"sort"
	"sync"
	"time"

	"github.com/prometheus/common/promslog"
	"github.com/prometheus/prometheus/model/labels"
	"github.com/prometheus/prometheus/model/textparse"
	"github.com/prometheus/prometheus/promql"
	"github.com/prometheus/prometheus/promql/parser"
	"github.com/prometheus/prometheus/rules"
	"github.com/prometheus/prometheus/storage"
	"github.com/prometheus/prometheus/tsdb"

	iii "github.com/iii-hq/iii/sdk/packages/go/iii"
)

type Manager struct {
	mu      sync.Mutex
	spaces  map[string]*Space
	client  *iii.Client
	baseDir string
}

func newManager(client *iii.Client, baseDir string) *Manager {
	return &Manager{spaces: map[string]*Space{}, client: client, baseDir: baseDir}
}

type Space struct {
	name    string
	dir     string
	manager *Manager

	db     *tsdb.DB
	engine *promql.Engine

	series map[string]labels.Labels

	rulesText string
	hasRules  bool
	groups    []*rules.Group
	opts      *rules.ManagerOptions
	parser    parser.Parser
	cap       *captureState
	notifSink []notifRecord
}

func (m *Manager) getSpaceLocked(name string) (*Space, *apiError) {
	if s := m.spaces[name]; s != nil {
		return s, nil
	}
	dir := filepath.Join(m.baseDir, "data", name)
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return nil, &apiError{Type: "execution", Message: err.Error()}
	}
	s := &Space{
		name:    name,
		dir:     dir,
		manager: m,
		series:  map[string]labels.Labels{},
		parser:  parser.NewParser(parser.Options{}),
	}

	opts := tsdb.DefaultOptions()
	huge := int64(500) * 365 * 24 * int64(time.Hour/time.Millisecond)
	opts.RetentionDuration = huge * 10
	opts.MinBlockDuration = huge
	opts.MaxBlockDuration = huge
	db, err := tsdb.Open(filepath.Join(dir, "tsdb"), promslog.NewNopLogger(), nil, opts, nil)
	if err != nil {
		return nil, &apiError{Type: "execution", Message: err.Error()}
	}
	s.db = db
	s.engine = promql.NewEngine(promql.EngineOpts{
		Logger:                   promslog.NewNopLogger(),
		MaxSamples:               50000000,
		Timeout:                  5 * time.Minute,
		LookbackDelta:            5 * time.Minute,
		NoStepSubqueryIntervalFn: func(int64) int64 { return int64(time.Minute / time.Millisecond) },
		EnableAtModifier:         true,
		EnableNegativeOffset:     true,
		Parser:                   s.parser,
	})

	s.loadSeries()
	s.loadRulesFromDisk()

	m.spaces[name] = s
	return s, nil
}

func (s *Space) addSeriesLocked(l labels.Labels) {
	key := string(l.Bytes(nil))
	if _, ok := s.series[key]; !ok {
		s.series[key] = l.Copy()
	}
}

func (s *Space) seriesPath() string {
	return filepath.Join(s.dir, "series.json")
}

func (s *Space) loadSeries() {
	b, err := os.ReadFile(s.seriesPath())
	if err != nil {
		return
	}
	var rows []map[string]string
	if err := json.Unmarshal(b, &rows); err != nil {
		return
	}
	for _, row := range rows {
		l := labels.FromMap(row)
		s.series[string(l.Bytes(nil))] = l
	}
}

func (s *Space) saveSeries() {
	rows := make([]map[string]string, 0, len(s.series))
	ls := make([]labels.Labels, 0, len(s.series))
	for _, l := range s.series {
		ls = append(ls, l)
	}
	sort.Slice(ls, func(i, j int) bool { return compareLabels(ls[i], ls[j]) < 0 })
	for _, l := range ls {
		rows = append(rows, labelsMap(l))
	}
	writeJSONAtomic(s.seriesPath(), rows)
}

func writeJSONAtomic(path string, v any) error {
	b, err := json.Marshal(v)
	if err != nil {
		return err
	}
	tmp := path + ".tmp"
	if err := os.WriteFile(tmp, b, 0o644); err != nil {
		return err
	}
	return os.Rename(tmp, path)
}

func parseSelectors(p parser.Parser, strs []string) ([][]*labels.Matcher, *apiError) {
	sets, err := p.ParseMetricSelectors(strs)
	if err != nil {
		return nil, &apiError{Type: "bad_data", Message: err.Error()}
	}
	for _, ms := range sets {
		ok := false
		for _, lm := range ms {
			if lm == nil || lm.Matches("") {
				break
			}
			ok = true
		}
		if !ok {
			return nil, &apiError{Type: "bad_data", Message: "match[] must contain at least one non-empty matcher"}
		}
	}
	return sets, nil
}

func matchesAny(l labels.Labels, sets [][]*labels.Matcher) bool {
	for _, ms := range sets {
		ok := true
		for _, m := range ms {
			if !m.Matches(l.Get(m.Name)) {
				ok = false
				break
			}
		}
		if ok {
			return true
		}
	}
	return false
}

func vectorResult(v promql.Vector) map[string]any {
	type item struct {
		l labels.Labels
		f float64
	}
	items := make([]item, 0, len(v))
	for _, sm := range v {
		if sm.F != sm.F {
			continue
		}
		items = append(items, item{l: sm.Metric, f: sm.F})
	}
	sort.Slice(items, func(i, j int) bool { return compareLabels(items[i].l, items[j].l) < 0 })
	out := make([]any, 0, len(items))
	for _, it := range items {
		out = append(out, map[string]any{"metric": labelsMap(it.l), "value": JSONFloat(it.f)})
	}
	return map[string]any{"resultType": "vector", "result": out}
}

func matrixResult(m promql.Matrix) map[string]any {
	type item struct {
		l    labels.Labels
		pts  []promql.FPoint
	}
	items := make([]item, 0, len(m))
	for _, ser := range m {
		pts := append([]promql.FPoint(nil), ser.Floats...)
		sort.SliceStable(pts, func(i, j int) bool { return pts[i].T < pts[j].T })
		items = append(items, item{l: ser.Metric, pts: pts})
	}
	sort.Slice(items, func(i, j int) bool { return compareLabels(items[i].l, items[j].l) < 0 })
	out := make([]any, 0, len(items))
	for _, it := range items {
		vals := make([]any, 0, len(it.pts))
		for _, p := range it.pts {
			vals = append(vals, []any{fmtMillis(p.T), JSONFloat(p.F)})
		}
		out = append(out, map[string]any{"metric": labelsMap(it.l), "values": vals})
	}
	return map[string]any{"resultType": "matrix", "result": out}
}

func (s *Space) evalInstant(ctx context.Context, query string, ts time.Time) any {
	qry, err := s.engine.NewInstantQuery(ctx, s.db, nil, query, ts)
	if err != nil {
		return errResult("bad_data", err.Error())
	}
	defer qry.Close()
	res := qry.Exec(ctx)
	if res.Err != nil {
		return errResult("execution", res.Err.Error())
	}
	switch v := res.Value.(type) {
	case promql.Vector:
		return vectorResult(v)
	case promql.Matrix:
		return matrixResult(v)
	case promql.Scalar:
		return map[string]any{"resultType": "scalar", "result": JSONFloat(v.V)}
	case promql.String:
		return map[string]any{"resultType": "string", "result": v.V}
	default:
		return errResult("execution", "unexpected result type")
	}
}

func (s *Space) evalRange(ctx context.Context, query string, start, end time.Time, step time.Duration) any {
	if end.Before(start) {
		return errResult("bad_data", "end timestamp must not be before start time")
	}
	if end.Sub(start)/step > 11000 {
		return errResult("bad_data", "exceeded maximum resolution of 11,000 points per timeseries")
	}
	qry, err := s.engine.NewRangeQuery(ctx, s.db, nil, query, start, end, step)
	if err != nil {
		return errResult("execution", err.Error())
	}
	defer qry.Close()
	res := qry.Exec(ctx)
	if res.Err != nil {
		return errResult("execution", res.Err.Error())
	}
	m, ok := res.Value.(promql.Matrix)
	if !ok {
		return errResult("execution", "unexpected result type")
	}
	return matrixResult(m)
}

func (m *Manager) handleWriteSamples(ctx context.Context, raw json.RawMessage) any {
	req, verr := validateObject(raw, []string{"space", "text", "time"}, []string{"space", "text", "time"})
	if verr != nil {
		return verr.result()
	}
	space, ok := rawString(req["space"])
	if !ok || !spaceRe.MatchString(space) {
		return invalidArg("invalid space").result()
	}
	text, ok := rawString(req["text"])
	if !ok {
		return invalidArg("invalid text").result()
	}
	timeStr, ok := rawString(req["time"])
	if !ok {
		return invalidArg("invalid time").result()
	}
	tm, ok := parseTimeStrict(timeStr)
	if !ok {
		return invalidArg("invalid time").result()
	}
	defaultTs := tm.UnixMilli()

	type rawSample struct {
		l  labels.Labels
		ts int64
		v  float64
	}
	samples := make([]rawSample, 0)
	p := textparse.NewPromParser([]byte(text), nil, false)
	for {
		e, err := p.Next()
		if err != nil {
			if errors.Is(err, io.EOF) {
				break
			}
			return errResult("bad_data", err.Error())
		}
		if e != textparse.EntrySeries {
			continue
		}
		_, tsPtr, val := p.Series()
		var lbls labels.Labels
		p.Labels(&lbls)
		if dup, hasDup := lbls.HasDuplicateLabelNames(); hasDup {
			return errResult("bad_data", "duplicate label name: "+dup)
		}
		filtered := make([]labels.Label, 0, lbls.Len())
		lbls.Range(func(lb labels.Label) {
			if lb.Value != "" {
				filtered = append(filtered, lb)
			}
		})
		lset := labels.New(filtered...)
		ts := defaultTs
		if tsPtr != nil {
			ts = *tsPtr
		}
		samples = append(samples, rawSample{l: lset, ts: ts, v: val})
	}

	m.mu.Lock()
	defer m.mu.Unlock()
	sp, aerr := m.getSpaceLocked(space)
	if aerr != nil {
		return aerr.result()
	}

	appended, outOfOrder, duplicate := 0, 0, 0
	for _, smp := range samples {
		app := sp.db.Appender(ctx)
		_, err := app.Append(0, smp.l, smp.ts, smp.v)
		if err != nil {
			_ = app.Rollback()
			classifyAppendError(err, &outOfOrder, &duplicate)
			continue
		}
		if err := app.Commit(); err != nil {
			classifyAppendError(err, &outOfOrder, &duplicate)
			continue
		}
		appended++
		sp.addSeriesLocked(smp.l)
	}
	if len(samples) > 0 {
		sp.saveSeries()
	}
	return map[string]any{"appended": appended, "out_of_order": outOfOrder, "duplicate": duplicate}
}

func classifyAppendError(err error, outOfOrder, duplicate *int) {
	if err == nil {
		return
	}
	if errors.Is(err, storage.ErrDuplicateSampleForTimestamp) {
		*duplicate++
		return
	}
	if errors.Is(err, storage.ErrOutOfOrderSample) || errors.Is(err, storage.ErrTooOldSample) || errors.Is(err, storage.ErrOutOfBounds) {
		*outOfOrder++
		return
	}
	// Any other rejection is treated as an out-of-order/dropped sample.
	*outOfOrder++
}

func (m *Manager) handleFindSeries(ctx context.Context, raw json.RawMessage) any {
	req, verr := validateObject(raw, []string{"space", "match"}, []string{"space", "match"})
	if verr != nil {
		return verr.result()
	}
	space, ok := rawString(req["space"])
	if !ok || !spaceRe.MatchString(space) {
		return invalidArg("invalid space").result()
	}
	match, ok := rawStringArray(req["match"])
	if !ok || len(match) < 1 {
		return invalidArg("invalid match").result()
	}
	m.mu.Lock()
	defer m.mu.Unlock()
	sp, aerr := m.getSpaceLocked(space)
	if aerr != nil {
		return aerr.result()
	}
	sets, aerr := parseSelectors(sp.parser, match)
	if aerr != nil {
		return aerr.result()
	}
	found := make([]labels.Labels, 0)
	for _, l := range sp.series {
		if matchesAny(l, sets) {
			found = append(found, l)
		}
	}
	sort.Slice(found, func(i, j int) bool { return compareLabels(found[i], found[j]) < 0 })
	out := make([]any, 0, len(found))
	for _, l := range found {
		out = append(out, labelsMap(l))
	}
	return map[string]any{"series": out}
}

func (m *Manager) handleListLabelValues(ctx context.Context, raw json.RawMessage) any {
	req, verr := validateObject(raw, []string{"space", "label", "match"}, []string{"space", "label"})
	if verr != nil {
		return verr.result()
	}
	space, ok := rawString(req["space"])
	if !ok || !spaceRe.MatchString(space) {
		return invalidArg("invalid space").result()
	}
	label, ok := rawString(req["label"])
	if !ok || label == "" {
		return invalidArg("invalid label").result()
	}
	var sets [][]*labels.Matcher
	if rawMatch, present := req["match"]; present {
		match, ok := rawStringArray(rawMatch)
		if !ok || len(match) < 1 {
			return invalidArg("invalid match").result()
		}
		m.mu.Lock()
		defer m.mu.Unlock()
		sp, aerr := m.getSpaceLocked(space)
		if aerr != nil {
			return aerr.result()
		}
		sets, aerr = parseSelectors(sp.parser, match)
		if aerr != nil {
			return aerr.result()
		}
		return sp.listLabelValuesLocked(label, sets)
	}
	m.mu.Lock()
	defer m.mu.Unlock()
	sp, aerr := m.getSpaceLocked(space)
	if aerr != nil {
		return aerr.result()
	}
	return sp.listLabelValuesLocked(label, sets)
}

func (s *Space) listLabelValuesLocked(label string, sets [][]*labels.Matcher) any {
	seen := map[string]struct{}{}
	for _, l := range s.series {
		if len(sets) > 0 && !matchesAny(l, sets) {
			continue
		}
		if !hasLabel(l, label) {
			continue
		}
		seen[l.Get(label)] = struct{}{}
	}
	vals := make([]string, 0, len(seen))
	for v := range seen {
		vals = append(vals, v)
	}
	sort.Strings(vals)
	if vals == nil {
		vals = []string{}
	}
	return map[string]any{"values": vals}
}
