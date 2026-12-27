package main

import (
	"bytes"
	"encoding/json"
	"math"
	"regexp"
	"strconv"
	"time"

	"github.com/prometheus/prometheus/model/labels"
)

type apiError struct {
	Type    string
	Message string
}

func (e *apiError) result() map[string]any {
	return map[string]any{"error": map[string]any{"type": e.Type, "message": e.Message}}
}

func errResult(typ, msg string) map[string]any {
	return (&apiError{Type: typ, Message: msg}).result()
}

func invalidArg(msg string) *apiError { return &apiError{Type: "invalid_argument", Message: msg} }

var (
	spaceRe = regexp.MustCompile(`^[A-Za-z0-9_.-]{1,64}$`)
	timeRe  = regexp.MustCompile(`^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d{1,3})?(Z|[+-]\d{2}:\d{2})$`)
)

func parseTimeStrict(s string) (time.Time, bool) {
	if !timeRe.MatchString(s) {
		return time.Time{}, false
	}
	t, err := time.Parse(time.RFC3339Nano, s)
	if err != nil {
		return time.Time{}, false
	}
	return t.UTC(), true
}

func isNull(raw json.RawMessage) bool {
	return string(bytes.TrimSpace(raw)) == "null"
}

func decodeObject(data []byte) (map[string]json.RawMessage, *apiError) {
	var m map[string]json.RawMessage
	dec := json.NewDecoder(bytes.NewReader(data))
	if err := dec.Decode(&m); err != nil || m == nil {
		return nil, invalidArg("request must be a JSON object")
	}
	return m, nil
}

func validateObject(data []byte, allowed []string, required []string) (map[string]json.RawMessage, *apiError) {
	m, err := decodeObject(data)
	if err != nil {
		return nil, err
	}
	allow := make(map[string]bool, len(allowed)+1)
	for _, k := range allowed {
		allow[k] = true
	}
	for k := range m {
		if k == "_caller_worker_id" {
			continue
		}
		if !allow[k] {
			return nil, invalidArg("unknown field " + k)
		}
	}
	for _, r := range required {
		if _, ok := m[r]; !ok {
			return nil, invalidArg("missing field " + r)
		}
	}
	return m, nil
}

func rawString(raw json.RawMessage) (string, bool) {
	if isNull(raw) {
		return "", false
	}
	t := bytes.TrimSpace(raw)
	if len(t) == 0 || t[0] != '"' {
		return "", false
	}
	var s string
	if err := json.Unmarshal(raw, &s); err != nil {
		return "", false
	}
	return s, true
}

func rawBool(raw json.RawMessage) (bool, bool) {
	if isNull(raw) {
		return false, false
	}
	t := bytes.TrimSpace(raw)
	if string(t) != "true" && string(t) != "false" {
		return false, false
	}
	return string(t) == "true", true
}

func rawStringArray(raw json.RawMessage) ([]string, bool) {
	if isNull(raw) {
		return nil, false
	}
	t := bytes.TrimSpace(raw)
	if len(t) == 0 || t[0] != '[' {
		return nil, false
	}
	var a []string
	if err := json.Unmarshal(raw, &a); err != nil {
		return nil, false
	}
	return a, true
}

func rawInteger(raw json.RawMessage) (int64, bool) {
	if isNull(raw) {
		return 0, false
	}
	t := bytes.TrimSpace(raw)
	if len(t) == 0 {
		return 0, false
	}
	if t[0] == '"' || t[0] == '{' || t[0] == '[' || t[0] == 't' || t[0] == 'f' {
		return 0, false
	}
	dec := json.NewDecoder(bytes.NewReader(raw))
	dec.UseNumber()
	var v any
	if err := dec.Decode(&v); err != nil {
		return 0, false
	}
	n, ok := v.(json.Number)
	if !ok {
		return 0, false
	}
	if i, err := strconv.ParseInt(string(n), 10, 64); err == nil {
		return i, true
	}
	f, err := strconv.ParseFloat(string(n), 64)
	if err != nil || math.IsNaN(f) || math.IsInf(f, 0) || math.Trunc(f) != f {
		return 0, false
	}
	if f < float64(math.MinInt64) || f >= float64(math.MaxInt64) {
		return 0, false
	}
	return int64(f), true
}

type JSONFloat float64

func (f JSONFloat) MarshalJSON() ([]byte, error) {
	v := float64(f)
	if math.IsNaN(v) {
		return []byte(`"NaN"`), nil
	}
	if math.IsInf(v, 1) {
		return []byte(`"Inf"`), nil
	}
	if math.IsInf(v, -1) {
		return []byte(`"-Inf"`), nil
	}
	return json.Marshal(v)
}

func fmtTime(t time.Time) string {
	return t.UTC().Format(time.RFC3339Nano)
}

func fmtMillis(ms int64) string {
	return time.UnixMilli(ms).UTC().Format(time.RFC3339Nano)
}

func labelsMap(l labels.Labels) map[string]string {
	m := make(map[string]string, l.Len())
	l.Range(func(lb labels.Label) {
		m[lb.Name] = lb.Value
	})
	return m
}

func compareLabels(a, b labels.Labels) int {
	return labels.Compare(a, b)
}

func hasLabel(l labels.Labels, name string) bool {
	found := false
	l.Range(func(lb labels.Label) {
		if lb.Name == name {
			found = true
		}
	})
	return found
}
