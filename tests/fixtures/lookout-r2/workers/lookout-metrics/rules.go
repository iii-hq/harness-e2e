package main

import (
	"context"
	"encoding/json"
	"net/url"
	"os"
	"path/filepath"
	"reflect"
	"sort"
	"strings"
	"time"
	"unsafe"

	"github.com/prometheus/common/model"
	"github.com/prometheus/common/promslog"
	"github.com/prometheus/prometheus/model/histogram"
	"github.com/prometheus/prometheus/model/labels"
	"github.com/prometheus/prometheus/model/metadata"
	"github.com/prometheus/prometheus/model/rulefmt"
	"github.com/prometheus/prometheus/model/value"
	"github.com/prometheus/prometheus/promql"
	"github.com/prometheus/prometheus/promql/parser"
	"github.com/prometheus/prometheus/rules"
	"github.com/prometheus/prometheus/storage"

	iii "github.com/iii-hq/iii/sdk/packages/go/iii"
)

type recordedSample struct {
	l labels.Labels
	v float64
}

type captureState struct {
	currentRule  int
	recorded     map[int][]recordedSample
	seriesTouched bool
}

type notifRecord struct {
	labels      labels.Labels
	annotations labels.Labels
	startsAt    time.Time
	endsAt      time.Time
}

type spaceAppendable struct {
	s *Space
}

type pendingSample struct {
	l labels.Labels
	v float64
}

type spaceAppender struct {
	inner   storage.AppenderV2
	s       *Space
	cap     *captureState
	pending []pendingSample
}

func (a *spaceAppendable) AppenderV2(ctx context.Context) storage.AppenderV2 {
	return &spaceAppender{inner: a.s.db.AppenderV2(ctx), s: a.s, cap: a.s.cap}
}

func (a *spaceAppender) Append(ref storage.SeriesRef, ls labels.Labels, st, t int64, v float64, h *histogram.Histogram, fh *histogram.FloatHistogram, opts storage.AOptions) (storage.SeriesRef, error) {
	r, err := a.inner.Append(ref, ls, st, t, v, h, fh, opts)
	if err == nil {
		a.pending = append(a.pending, pendingSample{l: ls.Copy(), v: v})
	}
	return r, err
}

func (a *spaceAppender) Commit() error {
	err := a.inner.Commit()
	if err != nil {
		a.pending = nil
		return err
	}
	for _, p := range a.pending {
		a.s.addSeriesLocked(p.l)
		if a.cap != nil && p.v != 0 && !value.IsStaleNaN(p.v) {
			name := p.l.Get(labels.MetricName)
			if name != "ALERTS" && name != "ALERTS_FOR_STATE" && a.cap.currentRule >= 0 {
				a.cap.recorded[a.cap.currentRule] = append(a.cap.recorded[a.cap.currentRule], recordedSample{l: p.l, v: p.v})
			}
		}
	}
	if len(a.pending) > 0 {
		a.cap.seriesTouched = true
	}
	a.pending = nil
	return nil
}

func (a *spaceAppender) Rollback() error {
	a.pending = nil
	return a.inner.Rollback()
}

type recordingRuleWrapper struct {
	inner *rules.RecordingRule
	idx   int
	s     *Space
}

func (w *recordingRuleWrapper) Name() string                { return w.inner.Name() }
func (w *recordingRuleWrapper) Labels() labels.Labels        { return w.inner.Labels() }
func (w *recordingRuleWrapper) Metadata() metadata.Metadata  { return w.inner.Metadata() }
func (w *recordingRuleWrapper) String() string              { return w.inner.String() }
func (w *recordingRuleWrapper) Query() parser.Expr          { return w.inner.Query() }
func (w *recordingRuleWrapper) SetLastError(err error)      { w.inner.SetLastError(err) }
func (w *recordingRuleWrapper) LastError() error            { return w.inner.LastError() }
func (w *recordingRuleWrapper) SetHealth(h rules.RuleHealth) { w.inner.SetHealth(h) }
func (w *recordingRuleWrapper) Health() rules.RuleHealth    { return w.inner.Health() }
func (w *recordingRuleWrapper) SetEvaluationDuration(d time.Duration) {
	w.inner.SetEvaluationDuration(d)
}
func (w *recordingRuleWrapper) GetEvaluationDuration() time.Duration {
	return w.inner.GetEvaluationDuration()
}
func (w *recordingRuleWrapper) SetEvaluationTimestamp(t time.Time) {
	w.inner.SetEvaluationTimestamp(t)
}
func (w *recordingRuleWrapper) GetEvaluationTimestamp() time.Time {
	return w.inner.GetEvaluationTimestamp()
}
func (w *recordingRuleWrapper) SetDependentRules(rs []rules.Rule) { w.inner.SetDependentRules(rs) }
func (w *recordingRuleWrapper) NoDependentRules() bool            { return w.inner.NoDependentRules() }
func (w *recordingRuleWrapper) DependentRules() []rules.Rule      { return w.inner.DependentRules() }
func (w *recordingRuleWrapper) SetDependencyRules(rs []rules.Rule) { w.inner.SetDependencyRules(rs) }
func (w *recordingRuleWrapper) NoDependencyRules() bool           { return w.inner.NoDependencyRules() }
func (w *recordingRuleWrapper) DependencyRules() []rules.Rule     { return w.inner.DependencyRules() }

func (w *recordingRuleWrapper) Eval(ctx context.Context, queryOffset time.Duration, ts time.Time, query rules.QueryFunc, externalURL *url.URL, limit int) (promql.Vector, error) {
	if w.s.cap != nil {
		w.s.cap.currentRule = w.idx
	}
	return w.inner.Eval(ctx, queryOffset, ts, query, externalURL, limit)
}

type persistedState struct {
	Groups []persistedGroup `json:"groups"`
}

type persistedGroup struct {
	Name  string          `json:"name"`
	Rules []persistedRule `json:"rules"`
}

type persistedRule struct {
	Name   string           `json:"name"`
	Health string           `json:"health,omitempty"`
	Active []persistedAlert `json:"active,omitempty"`
	Prev   []map[string]string `json:"prev,omitempty"`
}

type persistedAlert struct {
	State           int               `json:"state"`
	Labels          map[string]string `json:"labels"`
	Annotations     map[string]string `json:"annotations"`
	Value           float64           `json:"value"`
	ActiveAt        time.Time         `json:"activeAt"`
	FiredAt         time.Time         `json:"firedAt"`
	ResolvedAt      time.Time         `json:"resolvedAt"`
	LastSentAt      time.Time         `json:"lastSentAt"`
	ValidUntil      time.Time         `json:"validUntil"`
	KeepFiringSince time.Time         `json:"keepFiringSince"`
}

func (s *Space) rulesPath() string { return filepath.Join(s.dir, "rules.yaml") }
func (s *Space) statePath() string { return filepath.Join(s.dir, "state.json") }

func writeTextAtomic(path, text string) error {
	tmp := path + ".tmp"
	if err := os.WriteFile(tmp, []byte(text), 0o644); err != nil {
		return err
	}
	return os.Rename(tmp, path)
}

func (s *Space) buildGroups(text string) ([]*rules.Group, int, int, *apiError) {
	rgs, errs := rulefmt.Parse([]byte(text), false, model.UTF8Validation, s.parser, promslog.NewNopLogger())
	if len(errs) > 0 {
		msgs := make([]string, 0, len(errs))
		for _, e := range errs {
			msgs = append(msgs, e.Error())
		}
		return nil, 0, 0, &apiError{Type: "bad_data", Message: strings.Join(msgs, "; ")}
	}
	if len(rgs.Groups) == 0 {
		return nil, 0, 0, &apiError{Type: "bad_data", Message: "no rule groups in the file"}
	}
	notifyFunc := func(ctx context.Context, expr string, alerts ...*rules.Alert) {
		if len(alerts) == 0 {
			return
		}
		batch := make([]notifRecord, 0, len(alerts))
		for _, a := range alerts {
			if !a.ResolvedAt.IsZero() && a.LastSentAt.Sub(a.ResolvedAt) > 3*time.Minute {
				continue
			}
			startsAt := a.FiredAt
			endsAt := a.ValidUntil
			if !a.ResolvedAt.IsZero() {
				endsAt = a.ResolvedAt
			}
			batch = append(batch, notifRecord{
				labels:      a.Labels.Copy(),
				annotations: a.Annotations.Copy(),
				startsAt:    startsAt,
				endsAt:      endsAt,
			})
		}
		sort.Slice(batch, func(i, j int) bool { return compareLabels(batch[i].labels, batch[j].labels) < 0 })
		s.notifSink = append(s.notifSink, batch...)
	}
	opts := &rules.ManagerOptions{
		NameValidationScheme: model.UTF8Validation,
		ExternalURL:          &url.URL{},
		QueryFunc:            rules.EngineQueryFunc(s.engine, s.db),
		NotifyFunc:           notifyFunc,
		Context:              context.Background(),
		AppendableV2:         &spaceAppendable{s: s},
		Queryable:            s.db,
		Logger:               promslog.NewNopLogger(),
		ResendDelay:          time.Minute,
	}

	groups := make([]*rules.Group, 0, len(rgs.Groups))
	idx := 0
	totalRules := 0
	for _, rg := range rgs.Groups {
		itv := time.Duration(rg.Interval)
		if rg.Interval == 0 {
			itv = time.Minute
		}
		rlist := make([]rules.Rule, 0, len(rg.Rules))
		for _, r := range rg.Rules {
			expr, err := s.parser.ParseExpr(r.Expr)
			if err != nil {
				return nil, 0, 0, &apiError{Type: "bad_data", Message: err.Error()}
			}
			mLabels := rules.FromMaps(rg.Labels, r.Labels)
			if r.Alert != "" {
				ar := rules.NewAlertingRule(
					r.Alert, expr, time.Duration(r.For), time.Duration(r.KeepFiringFor),
					mLabels, labels.FromMap(r.Annotations), labels.EmptyLabels(), "", true, promslog.NewNopLogger(),
				)
				rlist = append(rlist, ar)
			} else {
				var meta metadata.Metadata
				if r.Metadata != nil {
					meta = *r.Metadata
				}
				rr := rules.NewRecordingRuleWithMetadata(r.Record, expr, mLabels, meta)
				rlist = append(rlist, &recordingRuleWrapper{inner: rr, idx: idx, s: s})
			}
			idx++
			totalRules++
		}
		g := rules.NewGroup(rules.GroupOptions{
			Name:          rg.Name,
			File:          "rules.yaml",
			Interval:      itv,
			Limit:         rg.Limit,
			Rules:         rlist,
			ShouldRestore: false,
			Opts:          opts,
			QueryOffset:   (*time.Duration)(rg.QueryOffset),
		})
		groups = append(groups, g)
	}
	s.opts = opts
	return groups, len(rgs.Groups), totalRules, nil
}

func fieldReflect(v reflect.Value, name string) reflect.Value {
	f := v.FieldByName(name)
	return reflect.NewAt(f.Type(), unsafe.Pointer(f.UnsafeAddr())).Elem()
}

func (s *Space) readPrevSeries(gr *rules.Group) [][]labels.Labels {
	field := fieldReflect(reflect.ValueOf(gr).Elem(), "seriesInPreviousEval")
	n := field.Len()
	out := make([][]labels.Labels, n)
	for i := 0; i < n; i++ {
		m := field.Index(i)
		iter := m.MapRange()
		for iter.Next() {
			val := iter.Value()
			cp := reflect.New(val.Type()).Elem()
			cp.Set(val)
			l := fieldReflect(cp, "labels").Interface().(labels.Labels)
			out[i] = append(out[i], l.Copy())
		}
	}
	return out
}

func (s *Space) saveState() {
	st := persistedState{Groups: make([]persistedGroup, 0, len(s.groups))}
	for _, gr := range s.groups {
		pg := persistedGroup{Name: gr.Name()}
		prev := s.readPrevSeries(gr)
		rs := gr.Rules()
		for i, r := range rs {
			pr := persistedRule{Name: r.Name(), Health: string(r.Health())}
			if i < len(prev) {
				for _, l := range prev[i] {
					pr.Prev = append(pr.Prev, labelsMap(l))
				}
			}
			if ar, ok := r.(*rules.AlertingRule); ok {
				ar.ForEachActiveAlert(func(a *rules.Alert) {
					pr.Active = append(pr.Active, persistedAlert{
						State:           int(a.State),
						Labels:          labelsMap(a.Labels),
						Annotations:     labelsMap(a.Annotations),
						Value:           a.Value,
						ActiveAt:        a.ActiveAt,
						FiredAt:         a.FiredAt,
						ResolvedAt:      a.ResolvedAt,
						LastSentAt:      a.LastSentAt,
						ValidUntil:      a.ValidUntil,
						KeepFiringSince: a.KeepFiringSince,
					})
				})
			}
			pg.Rules = append(pg.Rules, pr)
		}
		st.Groups = append(st.Groups, pg)
	}
	writeJSONAtomic(s.statePath(), st)
}

func (s *Space) restoreState() {
	b, err := os.ReadFile(s.statePath())
	if err != nil {
		return
	}
	var st persistedState
	if err := json.Unmarshal(b, &st); err != nil {
		return
	}
	for gi, pg := range st.Groups {
		if gi >= len(s.groups) {
			break
		}
		gr := s.groups[gi]
		rs := gr.Rules()
		field := fieldReflect(reflect.ValueOf(gr).Elem(), "seriesInPreviousEval")
		newSlice := reflect.MakeSlice(field.Type(), len(rs), len(rs))
		for ri := range rs {
			m := reflect.MakeMap(field.Type().Elem())
			if ri < len(pg.Rules) {
				pr := pg.Rules[ri]
				for _, lm := range pr.Prev {
					l := labels.FromMap(lm)
					elem := reflect.New(field.Type().Elem().Elem()).Elem()
					fieldReflect(elem, "labels").Set(reflect.ValueOf(l))
					m.SetMapIndex(reflect.ValueOf(string(l.Bytes(nil))), elem)
				}
			}
			newSlice.Index(ri).Set(m)
		}
		field.Set(newSlice)
		for ri, r := range rs {
			if ri >= len(pg.Rules) {
				break
			}
			pr := pg.Rules[ri]
			if pr.Health != "" {
				r.SetHealth(rules.RuleHealth(pr.Health))
			}
			if ar, ok := r.(*rules.AlertingRule); ok && len(pr.Active) > 0 {
				af := fieldReflect(reflect.ValueOf(ar).Elem(), "active")
				m := reflect.MakeMap(af.Type())
				for _, pa := range pr.Active {
					a := &rules.Alert{
						State:           rules.AlertState(pa.State),
						Labels:          labels.FromMap(pa.Labels),
						Annotations:     labels.FromMap(pa.Annotations),
						Value:           pa.Value,
						ActiveAt:        pa.ActiveAt,
						FiredAt:         pa.FiredAt,
						ResolvedAt:      pa.ResolvedAt,
						LastSentAt:      pa.LastSentAt,
						ValidUntil:      pa.ValidUntil,
						KeepFiringSince: pa.KeepFiringSince,
					}
					m.SetMapIndex(reflect.ValueOf(a.Labels.Hash()), reflect.ValueOf(a))
				}
				af.Set(m)
			}
		}
	}
}

func (s *Space) loadRulesFromDisk() {
	b, err := os.ReadFile(s.rulesPath())
	if err != nil {
		return
	}
	s.hasRules = true
	s.rulesText = string(b)
	groups, _, _, aerr := s.buildGroups(s.rulesText)
	if aerr != nil {
		return
	}
	s.groups = groups
	s.cap = &captureState{currentRule: -1, recorded: map[int][]recordedSample{}}
	s.restoreState()
}

func (m *Manager) handleLoadRules(ctx context.Context, raw json.RawMessage) any {
	req, verr := validateObject(raw, []string{"space", "text"}, []string{"space", "text"})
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
	m.mu.Lock()
	defer m.mu.Unlock()
	sp, aerr := m.getSpaceLocked(space)
	if aerr != nil {
		return aerr.result()
	}
	groups, ng, nr, aerr := sp.buildGroups(text)
	if aerr != nil {
		return aerr.result()
	}
	for i, g := range groups {
		if i < len(sp.groups) && g.Equals(sp.groups[i]) {
			groups[i] = sp.groups[i]
		}
	}
	sp.hasRules = true
	sp.rulesText = text
	sp.groups = groups
	sp.cap = &captureState{currentRule: -1, recorded: map[int][]recordedSample{}}
	writeTextAtomic(sp.rulesPath(), text)
	sp.saveState()
	return map[string]any{"groups": ng, "rules": nr}
}

func (m *Manager) handleRunRules(ctx context.Context, raw json.RawMessage) any {
	req, verr := validateObject(raw, []string{"space", "time", "notify"}, []string{"space", "time"})
	if verr != nil {
		return verr.result()
	}
	space, ok := rawString(req["space"])
	if !ok || !spaceRe.MatchString(space) {
		return invalidArg("invalid space").result()
	}
	timeStr, ok := rawString(req["time"])
	if !ok {
		return invalidArg("invalid time").result()
	}
	ts, ok := parseTimeStrict(timeStr)
	if !ok {
		return invalidArg("invalid time").result()
	}
	notify := false
	if rawNotify, present := req["notify"]; present {
		v, ok := rawBool(rawNotify)
		if !ok {
			return invalidArg("invalid notify").result()
		}
		notify = v
	}
	m.mu.Lock()
	defer m.mu.Unlock()
	sp, aerr := m.getSpaceLocked(space)
	if aerr != nil {
		return aerr.result()
	}
	sp.cap = &captureState{currentRule: -1, recorded: map[int][]recordedSample{}}
	sp.notifSink = nil
	for _, g := range sp.groups {
		g.Eval(ctx, ts)
	}
	sp.saveState()
	if sp.cap.seriesTouched {
		sp.saveSeries()
	}

	recorded := make([]any, 0)
	idxs := make([]int, 0, len(sp.cap.recorded))
	for idx := range sp.cap.recorded {
		idxs = append(idxs, idx)
	}
	sort.Ints(idxs)
	for _, idx := range idxs {
		smps := sp.cap.recorded[idx]
		sort.Slice(smps, func(i, j int) bool { return compareLabels(smps[i].l, smps[j].l) < 0 })
		for _, smp := range smps {
			recorded = append(recorded, map[string]any{"metric": labelsMap(smp.l), "value": JSONFloat(smp.v)})
		}
	}

	alerts := make([]any, 0)
	failed := make([]any, 0)
	for _, g := range sp.groups {
		for _, r := range g.Rules() {
			if r.Health() == rules.HealthBad {
				failed = append(failed, map[string]any{"group": g.Name(), "rule": r.Name()})
			}
			if ar, ok := r.(*rules.AlertingRule); ok {
				list := ar.ActiveAlerts()
				sort.Slice(list, func(i, j int) bool { return compareLabels(list[i].Labels, list[j].Labels) < 0 })
				for _, a := range list {
					state := ""
					switch a.State {
					case rules.StatePending:
						state = "pending"
					case rules.StateFiring:
						state = "firing"
					default:
						continue
					}
					alerts = append(alerts, map[string]any{
						"labels":      labelsMap(a.Labels),
						"annotations": labelsMap(a.Annotations),
						"state":       state,
						"activeAt":    fmtTime(a.ActiveAt),
						"value":       JSONFloat(a.Value),
					})
				}
			}
		}
	}

	notifications := make([]any, 0, len(sp.notifSink))
	for _, n := range sp.notifSink {
		notifications = append(notifications, map[string]any{
			"labels":      labelsMap(n.labels),
			"annotations": labelsMap(n.annotations),
			"startsAt":    fmtTime(n.startsAt),
			"endsAt":      fmtTime(n.endsAt),
		})
	}

	resp := map[string]any{
		"recorded":      recorded,
		"alerts":        alerts,
		"failed":        failed,
		"notifications": notifications,
	}

	if notify {
		notified := true
		if len(notifications) > 0 {
			payload, _ := json.Marshal(map[string]any{
				"space":  space,
				"now":    timeStr,
				"alerts": notifications,
			})
			callCtx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
			rawResp, err := m.client.Call(callCtx, iii.CallRequest{
				FunctionID: "lookout::post_alerts",
				Payload:    payload,
			})
			cancel()
			if err != nil {
				notified = false
			} else {
				var obj map[string]any
				if json.Unmarshal(rawResp, &obj) == nil {
					if e, ok := obj["error"]; ok && e != nil {
						notified = false
					}
				}
			}
		}
		resp["notified"] = notified
	}
	return resp
}

