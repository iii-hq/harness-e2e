# Alertmanager route-match fixture

Frozen `prometheus/alertmanager` at tag `v0.34.1` (commit
`73c6bfe7393929211294c1954f30d8ed78e4d0ad`). The Git bundle is a depth-1
snapshot of that commit. The upstream URL is provenance.

`cases.json` holds the two route trees and the 18 label sets the runner
sends to `route::match`. Cases come from `dispatch/route_test.go`
`TestRouteMatch` and from `config/testdata/conf.good.yml`. Every receiver
name, label name and label value is a `{placeholder}`: for each probe the
runner draws a fresh name for every placeholder and computes the expected
answer with its own copy of Alertmanager's matching. It holds no answer.

`oracle.json` holds upstream's own answers for the same cases under their
original names. Only the unit tests read it, to check the runner's matcher;
it is not compiled into the runner binary.

The Alertmanager sources remain under the Apache License 2.0 in
`LICENSE`.
