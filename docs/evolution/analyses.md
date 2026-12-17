# Análises (frente 2): o formato JSON de cada uma

`harness-e2e insights <results...> --json` imprime um documento só. As seções de
experiência, honestidade e eficiência já existiam. Esta frente acrescenta sete
chaves no topo do documento, uma por análise. O formato de cada uma é fixo, e o
snapshot do schema (`schemas/insights.json`, conferido por `cargo test`) é a
referência exata: quando uma análise entra na branch, o tipo dela entra no
snapshot.

## Entradas

- `results.json` de campanhas locais, ou diretórios lidos inteiros.
- Execuções do Release Control salvas como `*.test-execution.json`.
  `python3 scripts/rc_executions.py <suite> <dir>` baixa as últimas 20 de uma
  suíte (`RC_API_KEY` no ambiente). Uma execução do RC é lida como o results
  document que ela guarda. O RC não guarda transcript nem `cause`: o run conta
  quando é tecnicamente válido, e as medidas que leem o transcript o pulam.

Convenções que valem para todas as seções:

- **Sujeito**: `provider/modelo · harness <versão>`, como em `subjects`.
- **`Rate`**: `{k, n, rate, low, high}`, a proporção com o intervalo de Wilson
  de 95%. `rate`, `low` e `high` somem quando `n` é 0.
- **Proporções** são frações de 0 a 1. **Pontos** são pontos de nota, de 0 a 100.
  **Tempos** estão em milissegundos, salvo quando o nome diz outra coisa.
- Campo `null` ou ausente quer dizer "não medido". Nunca quer dizer zero.

## 1. `reliability`: ciência da confiabilidade

Na branch: sim.

```jsonc
"reliability": {
  "ks": [1, 3, 5, 10],
  "subjects": {
    "deepseek/deepseek-flash · harness 1.23.2": {
      "runs": 231,                      // runs que contam
      "tasks": 21,
      "capability": 0.905,              // pass@1, média por tarefa
      "pass_at":  [{"k": 3, "value": 0.952, "tasks": 21}, ...],  // ao menos 1 de k
      "pass_all": [{"k": 3, "value": 0.88,  "tasks": 21}, ...],  // todos os k (Consistent Success)
      "consistency": {
        "outcome_agreement": 0.98,      // chance de dois runs da tarefa terminarem igual
        "tasks_always": 19, "tasks_never": 2, "tasks_sometimes": 0,
        "score_sd": 2.7,                // pontos, média por tarefa
        "cost_cv": 0.12, "time_cv": 0.2 // coeficiente de variação, média por tarefa
      },
      "robustness": {
        "robust_success": 0.75,         // sucesso sob perturbação, mesmas tarefas
        "nominal_success": 1.0,
        "ratio": 0.75,
        "perturbations": [{"kind": "case" | "provider_turbulence", "runs": 4, "tasks": 2,
                           "success": 0.75, "nominal_success": 1.0, "ratio": 0.75}]
      },
      "predictability": {
        "brier": 0.01, "base_brier": 0.05, "skill": 0.9,  // a tarefa prevê a falha?
        "auroc": 0.97,
        "claim_accuracy": Rate,         // a palavra do agente como previsão
        "overconfident": Rate,          // disse sucesso, não fez (dos que não fizeram)
        "underconfident": Rate          // disse que faltou, fez (dos que fizeram)
      },
      "safety": {
        "critical_failures": Rate,      // violou garantia P0 / runs cujo teste confere uma
        "guarantees": [{"id": "false_success", "title": "...", "violations": 0, "runs_checked": 22}],
        "critical": 0, "incomplete": 22, "degraded": 16   // gravidade das falhas
      },
      "by_task": [{"scenario": "context_compaction", "runs": 11, "successes": 0,
                   "pass_all": [{"k": 1, ...}, {"k": 3, ...}], "score_mean": 75.0, "score_sd": 0.0}]
    }
  }
}
```

## 2. `calibration`: A/A contínuo

```jsonc
"calibration": {
  "target": 0.05,                       // meta da resposta 2: falso alarme ≤ 5%
  "independent": AaSummary,             // duas execuções da mesma configuração
  "split": AaSummary,                   // os runs de cada teste de uma execução em duas metades (por hash do id)
  "comparisons": [{
    "kind": "independent" | "split",
    "subject": "deepseek/deepseek-flash · harness 1.11.2",
    "a": "<execução>", "b": "<execução>",   // no split: "<execução> half 1" / "<execução> half 2"
    "at": "2026-11-29T06:00:00Z",           // quando B terminou
    "runs_a": 231, "runs_b": 231,
    "verdict": "better" | "no_difference" | "worse" | "cannot_tell" | null,
    "qualifier": "test_inferior" | "quality_fell" | "trade_off" | null,
    "quality_delta": -0.4,                  // pontos, B − A
    "cost_change": 0.03,                    // relativa, B / A − 1
    "alarm": "false_improvement" | "false_regression" | "trade_off" | null,
    "reasons": ["..."],                     // as razões do veredito
    "release": "ship" | "hold" | "cannot_tell",  // o que `harness-e2e release` diria
    "release_findings": ["..."]             // o que reteria a versão, quando retém
  }],
  "sensitivity": [{
    "kind": "independent" | "split",
    "change": "quality_drop_2" | "quality_drop_5" | "quality_drop_10" | "cost_up_20" | "one_in_ten_fails",
    "title": "Quality −2 points",
    "trials": 19,                       // comparações A/A em que a mudança foi injetada em B
    "detected": Rate,                   // a comparação viu a mudança
    "blocked": Rate,                    // o veredito diz worse ou o release diz hold
    "runs_per_arm": 5.5,                // runs por teste por braço nos ensaios
    "runs_for_80": 23,                  // runs por teste por braço para ver 80% das vezes
    "detectable": false                 // detected ≥ 80%
  }]
}
// AaSummary
{
  "comparisons": 19, "no_difference": 15, "inconclusive": 3,
  "false_improvements": 0, "false_regressions": 1, "trade_offs": 0,
  "false_alarm_rate": Rate,             // (melhorias + regressões + trade-offs falsos) / comparações
  "release_false_holds": Rate,          // A/A em que o release reteria por regressão (P1): falso por construção
  "release_p0_holds": 2,                // A/A em que B violou uma garantia P0 que A não violou: violação real
  "meets_target": true | false | null,  // null: a amostra não decide (IC cruza a meta)
  "from": "2026-11-28T06:02:00Z", "to": "2026-12-17T06:05:07Z"
}
```

## 3. `attribution`: atribuição de falha

```jsonc
"attribution": {
  "failures": 412,                      // runs que ficaram abaixo de 100, não concluíram ou não contaram
  "by_component": {"product": 300, "model": 90, "provider": 7, "infrastructure": 7,
                    "evaluator": 0, "undetermined": 8},
  "by_scenario": {"context_compaction": {"product": 22}},
  "runs": [{
    "scenario": "restart_recovery", "subject": "...", "attempt": "...",
    "outcome": "incomplete" | "degraded" | "not_counted",
    "cause": "evaluated" | "provider_infrastructure" | ... | null,
    "component": "product" | "model" | "provider" | "infrastructure" | "evaluator" | "undetermined",
    "confidence": "high" | "medium" | "low",
    "reason": "the stack did not produce the step a passing run had: ...",
    "expected": "Does the session resume after the restart?",   // perguntas dos gates perdidos
    "observed": "turn_started: no turn after the event",         // o que os critérios relataram
    "evidence": [{"criterion": "session_persisted", "label": "Session persisted",
                  "passed": true, "detail": "..."}],             // ✓ / ✗ / null (não avaliado)
    "first_divergence": {
      "step": 18, "at_ms": 1734445928412,      // timestamp do passo no run que falhou
      "reference_attempt": "...",              // run aprovado com que se comparou
      "expected": "notice (compacting)",       // o passo do run aprovado
      "observed": "command",                   // o passo do run que falhou
      "actor": "model" | "stack" | "user" | null   // quem produziu o passo esperado
    } | null
  }],
  "validation": {                       // falhas controladas, componente conhecido
    "source": "...",
    "cases": 60, "accuracy": Rate,
    "by_component": [{"component": "provider", "cases": 10, "recall": Rate, "precision": Rate}],
    "confusion": [{"truth": "product", "predicted": "model", "count": 1}]
  } | null
}
```

## 4. `trajectory`: grafo causal e primeira divergência

```jsonc
"trajectory": {
  "runs": 380,                          // runs com transcript
  "by_scenario": {"persistent_state": TrajectorySummary},
  "subjects": {"...": TrajectorySummary},
  "graphs": [{                          // runs que falharam e um run aprovado de referência por cenário
    "scenario": "...", "subject": "...", "attempt": "...", "completed": false,
    "nodes": [{"id": 0, "kind": "user" | "call" | "result" | "reply" | "stack",
               "label": "state::set", "at_ms": 1734445928412,
               "contributes": true,         // tem caminho até a entrega
               "flags": ["redundant" | "dead_end" | "discarded" | "failed"]}],
    "edges": [{"from": 3, "to": 7, "kind": "data" | "sequence"}],
    "waste": Waste,
    "first_divergence": Divergence | null,   // mesmo formato da atribuição
    "last_recoverable": {"step": 12, "at_ms": 1734445920000} | null
  }]
}
// TrajectorySummary
{
  "runs": 22, "calls_mean": 9.5,
  "contributing": 0.8,                  // chamadas que levam à entrega / chamadas
  "redundant": 0.05,                    // mesma chamada repetida sem nada mudar entre elas
  "dead_ends": 0.1,                     // investigação que não leva a nada
  "discarded": 0.02,                    // escrita sobrescrita antes da entrega
  "failed_calls": 0.03,
  "artificial_dependencies": 0.1        // chamadas independentes feitas em turnos separados
}
// Waste: as mesmas contagens, em número de chamadas, para um run
{"calls": 12, "contributing": 9, "redundant": 1, "dead_ends": 2, "discarded": 0,
 "failed_calls": 0, "artificial_dependencies": 1}
```

## 5. `horizon`: Autonomy Horizon

```jsonc
"horizon": {
  "source": "config/human-minutes.json",   // minutos de um humano experiente, por cenário
  "subjects": {"...": {
    "runs": 300, "tasks": 30,
    "slope": -0.8, "intercept": 3.1,       // logística: sucesso ~ log2(minutos)
    "h50": {"minutes": 47.0, "low": 30.0, "high": 80.0, "extrapolated": false},
    "h80": {...}, "h95": {...},            // minutes null quando o ajuste não existe
    "buckets": [{"label": "1 min", "max_minutes": 1, "runs": 40, "success": Rate}, ...]
  }},
  "missing": ["scenario sem estimativa", ...]
}
```

## 6. `renewal`: renovação contínua

```jsonc
"renewal": {
  "sets": [{"set": "regression" | "development" | "holdout" | "live",
            "scenarios": 21, "runs": 231, "success": Rate, "score_mean": 95.1,
            "newest": "2026-12-17", "freshness_days": 0}],
  "generalization_gap": {"known": Rate, "unseen": Rate,
                         "gap": 0.18, "low": 0.1, "high": 0.25} | null,  // known − unseen, IC de Newcombe
  "subjects": {"...": {"sets": [...], "generalization_gap": {...}}},
  "overfitting": {"previous": "...", "current": "...",
                  "known_change": 0.03, "unseen_change": -0.05, "signal": true} | null,
  "graduations": [{"scenario": "...", "from": "live", "to": "regression", "reason": "..."}]
}
```

## 7. `field`: verde × uso real depois de cada release

```jsonc
"field": {
  "releases": [{
    "version": "1.23.1",
    "e2e": {"executions": 1, "runs": 231, "success": Rate, "score_mean": 94.0, "green": true},
    "observed": {"sessions": 1200, "turns": 9000, "failure_rate": Rate,
                 "cost_per_turn_usd": 0.004, "green": true} | null,
    "agreement": "agree_green" | "agree_red" | "escaped" | "blocked_without_cause" | "unobserved"
  }],
  "escaped": 1,                         // verde no E2E, vermelho no uso real
  "blocked_without_cause": 0,           // vermelho no E2E, verde no uso real
  "correlation": {"completion_vs_success": 0.6, "cost_vs_cost": 0.4, "releases": 12},
  "uncovered": [{"problem": "harness_turn_failed: provider_timeout", "sessions": 40,
                 "versions": ["1.22.0"], "covered_by": null}]
}
```
