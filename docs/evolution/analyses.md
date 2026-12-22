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
    "qualifier": "lost_runs" | "test_inferior" | "fewer_completed" | "quality_fell" | "trade_off" | null,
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
  "release_p0_holds": 0,                // A/A em que B violou uma garantia P0 que A não violou: um evento
                                        // nos runs de B, não ruído do veredito; ler release_findings. Eram 2
                                        // (1 nas independentes) até o release ler só a violação: no
                                        // persistent_state, a migração não aplicada não é dado perdido
  "meets_target": true | false | null,  // null: a amostra não decide (IC cruza a meta)
  "from": "2026-11-28T06:02:00Z", "to": "2026-12-17T06:05:07Z"
}
```

**Campanha A/A da rodada 3** (18/12; [`results/aa-campaign.json`](results/aa-campaign.json), no formato que a Console lê em `<runs_dir>/aa/`):
- **Desenho:** 146 execuções do mesmo conjunto de 19 testes, 3 runs cada, `deepseek-flash` no Harness 1.23.2, pareadas em 73 comparações independentes. Foram 8.322 runs, a US$ 84,49.
- **Alarme falso:** 2/73 = 2,7% (Wilson 95%: 0,8% a 9,5%). Os dois vieram do custo (−7,7% e +17,8%), e nenhum da qualidade.
- **Meta de 5%:** ainda não está provada, porque o intervalo cruza a meta (`meets_target: null`). Nessa taxa, provar a meta pede umas 340 comparações.
- **Retenções do release:** nenhuma retenção falsa por regressão (0/73). As 73 retêm por um P0 real nos dois braços: o `stop_cascade` do `steer_and_stop` com DeepSeek.

## 3. `attribution`: atribuição de falha

Cada run que ficou abaixo de 100, não concluiu ou não contou, com o
componente que falhou. A primeira regra que decide vence:

1. a causa que o runner gravou (`cause`; no Release Control, `failureCode`):
   provedor, infraestrutura e avaliador com confiança alta; pedido que o
   Harness montou errado é do produto; contexto estourado, do produto
   (média: o Harness gerencia o contexto); orçamento e formato do planner,
   do modelo (média). Uma causa de confiança média cede ao caminho quando
   ele mostra a stack se comportando mal antes (produto, provedor ou
   infraestrutura num passo da stack): o orçamento acabou porque a stack
   errou;
2. o caminho contra os runs do mesmo teste que passaram com 100 (os do mesmo
   sujeito quando há dois ou mais; sem nenhum com 100, os que concluíram;
   sem nenhum deste comportamento, os de outro comportamento do teste, com
   confiança baixa): o primeiro passo que nenhum deles deu decide pelo seu
   autor. Um erro de função para uma chamada com a forma de
   uma que a stack serviu num run aprovado é do produto (da infraestrutura
   se o erro diz que a função ou o worker sumiu ou não respondeu); para
   outra chamada, do modelo. Uma linha de recuperação do provedor é do
   provedor (a geração que o próprio Harness substituiu,
   `superseded_generation`, não); uma linha que recusa a saída do modelo
   (contrato de saída, argumentos, formato), do modelo; o limite de turnos,
   do modelo; outra linha da stack, do produto. Se não há passo novo, o
   passo que todos os aprovados deram e este não: da stack (uma
   notificação), produto; do modelo, modelo. Sem passo novo nem faltando:
   uma resposta final com outros números ou outra afirmação que os
   aprovados do mesmo caso é do modelo; muito mais chamadas que qualquer
   aprovado (mais de 1,5 vez o máximo + 2), do modelo; um gate perdido que
   leu a mesma evidência que o mesmo gate de um aprovado (ids, números e
   horas à parte) é do avaliador; os passos dos aprovados em outra ordem,
   do modelo (baixa); senão, do produto: o agente fez o que os aprovados
   fizeram e respondeu como eles, e o que falhou é o que o teste conferiu
   da stack, que o transcript não mostra. Com menos de três aprovados a
   confiança cai para baixa;
3. sem transcript (Release Control) ou sem aprovado, o histórico: a mesma
   configuração passa em outros runs (modelo, baixa); o mesmo modelo passa
   em outra versão do Harness e nunca nesta (produto, média); outros modelos
   passam nesta versão (modelo, baixa); senão, indeterminado.

```jsonc
"attribution": {
  "failures": 526,                      // runs que ficaram abaixo de 100, não concluíram ou não contaram
  "by_component": {"product": 264, "model": 262},   // só os componentes que aparecem
  "by_scenario": {"context_compaction": {"product": 88}},
  "runs": [{
    "scenario": "binding_contract_probe", "subject": "deepseek/deepseek-flash · harness 1.23.2",
    "attempt": "...",
    "outcome": "incomplete" | "degraded" | "not_counted",
    "cause": "evaluated" | "provider_infrastructure" | ... | null,   // null no Release Control
    "component": "product" | "model" | "provider" | "infrastructure" | "evaluator" | "undetermined",
    "confidence": "high" | "medium" | "low",
    "reason": "the same model passes the test on harness 1.11.2 (33 of 33) and never on harness 1.23.2 (11 runs)",
    "expected": "Does a wake notify once per burst event, cut a long event to 8,000 characters, ...",
                                        // descrição dos gates perdidos (senão dos critérios); null se nenhum
    "observed": "wakes: wake.truncated: {\"lengths\":[8242], ...}",   // o que relataram, e as mensagens de falha (300 caracteres cada)
    "evidence": [{"criterion": "session_persisted", "label": "Session persisted", "gate": true,
                  "passed": true | false | null,   // null: não deu para verificar
                  "detail": "..."}],
    "first_divergence": {
      "step": 18,                               // índice do passo no run que falhou
      "at_ms": 1734445928412,                   // quando o deu (ou o último passo, se parou antes)
      "reference_attempt": "...",               // o aprovado mais próximo
      "expected": "call harness::todo" | null,  // o passo que se esperava
      "observed": "reply" | null,               // o passo que o run deu (null: terminou antes)
      "actor": "model" | "stack" | "user"       // quem produz o passo que decidiu
    } | null
  }],
  "validation": {                       // contra falhas de componente conhecido; ausente sem verdade
    "source": "agents of known quality + default/truth",
    "cases": 111, "accuracy": Rate,
    "by_component": [{"component": "provider", "cases": 16, "recall": Rate, "precision": Rate}],
    "confusion": [{"truth": "product", "predicted": "model", "count": 2}],
    "missing": 0                        // falhas conhecidas que os documentos não têm como run que falhou
  }
}
```

Passos de um run (`transcript::steps`): `user message`, `stack message`,
`call <função>` (sem o sufixo hexadecimal que a fixture sorteia),
`reply`, `error from <função>` (o resultado de função com erro),
`empty result from <função>` (um resultado vazio ou `(no output)`),
`no result from <função>` (uma chamada que nenhum resultado respondeu; um
resultado bom não é passo) e as linhas custom por tipo e código
(`recovery (router/stream_idle_timeout)`, `notice (max_turns)`); avisos de
hook e `runtime_context` não são passos.

A verdade vem de `insights --attribution-truth <arquivo>` (objeto: id da
tentativa → componente) e, sozinha, dos runs dos agentes de qualidade
conhecida (`config/agents`) que cumpriram o papel: modelo por construção.
`scripts/attribution_faults.py <resultados> <saída>` faz falhas
controladas a partir de runs reais que passaram (sintéticas):

| falha | componente |
|---|---|
| a notificação da stack não chega | produto |
| uma chamada já servida volta com erro | produto |
| o modelo chama uma função que nenhum aprovado chamou | modelo |
| o modelo para no meio e diz que terminou | modelo |
| a resposta final dá outro número | modelo |
| o stream do provedor trava e o run se perde depois | provedor |
| o mesmo transcript e a mesma evidência, um gate marcado perdido | avaliador |

Falhas reais, além das sintéticas:

- **produto**: o Harness Lab da frente 3 (`~/tmp/exp/campaigns/{mut,hist}`),
  que reinjeta bugs reais do Harness e mutações. Verdade: os runs contados
  que não concluíram num braço com bug de um teste que o braço sem bug
  conclui em todos os runs;
- **infraestrutura**: a stack com `max_children: 0`, que o preflight do runner
  pega antes de o agente começar.

Validação em 17/12 (deepseek-flash e Haiku, harness 1.23.x):

| fonte | casos | acerto |
|---|---|---|
| agentes de qualidade conhecida (frente 1) | 122 | 97,5% (modelo) |
| bugs reais do Harness Lab | 32 | 71,9% (produto; precisão 88,5%) |
| stack mal configurada | 9 | 100% (infraestrutura) |
| só reais | 163 | 92,6% (IC 87,6–95,7%) |
| reais + sintéticas | 274 | 93,1% (IC 89,4–95,5%) |

Limite conhecido: um bug do produto que muda o que o modelo faz depois
(validação desligada, passo reentregue que repete chamadas) aparece como
o modelo tomando outro caminho, e sai como do modelo.

## 4. `trajectory`: grafo causal e primeira divergência

O run como grafo (`src/intelligence/trajectory.rs`). Nós são os passos do
transcript raiz (os mesmos da atribuição) e os resultados que voltaram bem.
Arestas: chamada → seu resultado (`sequence`); quem produziu por último um
valor distintivo (id, chave, caminho, número, nome de função) → quem o usa
(`data`), a partir da mensagem do usuário ou da stack ou de um resultado. A
entrega é a resposta final e toda escrita que funcionou e não foi
sobrescrita; um nó contribui se há caminho dele até a entrega.

Desperdício, por chamada:
- `redundant`: a mesma chamada, mesmos argumentos, depois de ter funcionado
  e sem escrita no meio (inclui sondagem repetida);
- `dead_end`: leitura cujo resultado não chega a nada entregue;
- `discarded`: escrita de função que guarda (set, write, update, create,
  put, save, patch, store) sobrescrita no mesmo alvo antes do fim;
- `failed`: chamada que voltou com erro;
- `artificial_dependency`: chamada feita um turno depois do que podia: nada
  que usa veio do turno anterior, ela não responde a uma mensagem nova e não
  age sobre o que o turno anterior escreveu.

```jsonc
"trajectory": {
  "runs": 627,                          // runs com transcript
  "by_scenario": {"persistent_state": TrajectorySummary},
  "subjects": {"anthropic/claude-haiku-5-5 · harness 1.23.2": TrajectorySummary},
  "wastes": [{"scenario": "...", "subject": "...", "attempt": "...",
              "completed": true, "waste": Waste}],          // todo run com transcript
  "graphs": [{                          // runs que ficaram abaixo de 100 e um aprovado por teste
    "scenario": "...", "subject": "...", "attempt": "...", "completed": false,
    "nodes": [{"id": 0, "kind": "user" | "call" | "result" | "reply" | "stack",
               "label": "state::set",   // função sem o sufixo sorteado; "reply"; tipo da linha custom
               "at_ms": 1734445928412 | null,
               "step": 4 | null,        // índice nos passos (o que first_divergence.step conta); null num resultado bom
               "contributes": true,
               "flags": ["redundant" | "dead_end" | "discarded" | "failed" | "artificial_dependency"]}],
    "edges": [{"from": 3, "to": 7, "kind": "data" | "sequence"}],
    "waste": Waste,
    "first_divergence": Divergence | null,   // o da atribuição (§3)
    "last_recoverable": {"step": 12, "at_ms": 1734445920000 | null} | null   // o passo antes da divergência
  }]
}
// TrajectorySummary: parcelas das chamadas (null sem chamadas)
{
  "runs": 22, "calls_mean": 9.5,
  "contributing": 0.8, "redundant": 0.05, "dead_ends": 0.1, "discarded": 0.02,
  "failed_calls": 0.03, "artificial_dependencies": 0.1
}
// Waste: as mesmas contagens, em chamadas, para um run
{"calls": 12, "contributing": 9, "redundant": 1, "dead_ends": 2, "discarded": 0,
 "failed_calls": 0, "artificial_dependencies": 1}
```

## 5. `horizon`: Autonomy Horizon

Cada teste tem o tempo, em minutos, que uma pessoa competente (que conhece a
área, não o contexto do teste) leva para fazê-lo à mão:
`config/human-minutes.json`, mínimo e máximo com o porquê, estimativa do
autor; os cenários que declaram `characterization.human_horizon` ficam com o
deles (um teste confere). O ponto é a média geométrica da faixa.

Por sujeito: regressão logística da conclusão de cada run que conta sobre
log2 dos minutos, cada teste pesando um, com uma crista leve. H50, H80 e
H95 são os minutos em que a chance cai a 50, 80 e 95%. O intervalo vem de
1.000 reamostragens dos testes (semente fixa). Só há horizonte quando a
queda é clara: 97,5% das reamostragens com inclinação negativa. Sem queda
clara, `minutes` é null e `low` é o teste mais longo quando a conclusão
nele ainda chega ao nível: o horizonte é pelo menos isso.

```jsonc
"horizon": {
  "source": "config/human-minutes.json",
  "subjects": {"deepseek/deepseek-flash · harness 1.23.2": {
    "runs": 378, "tasks": 36,
    "shortest_minutes": 1.4, "longest_minutes": 339.4,
    "slope": 0.30, "intercept": 2.1,    // log-odds de concluir por dobra do tamanho; null se o ajuste falha
    "h50": {"minutes": null,             // minutos humanos em que a chance cai a 50%
            "low": 339.4,                 // IC 95% (ou, sem queda clara, "pelo menos")
            "high": null,
            "extrapolated": false},       // fora da faixa testada
    "h80": HorizonPoint, "h95": HorizonPoint,
    "buckets": [{"from_minutes": 0, "to_minutes": 2, "tasks": 4, "runs": 62, "success": Rate}]
                                          // faixas 0–2, 2–8, 8–30, 30–120, 120–480, 480+
  }},
  "missing": ["context_engineering"]      // testes nos documentos sem estimativa
}
```

## 6. `renewal`: renovação contínua

`config/benchmark-sets.json` define os conjuntos. Cada run contado cai em um:

- **holdout**: o teste está reservado no arquivo (oito testes que nenhuma
  suíte roda, então nenhuma mudança do Harness foi ajustada contra eles) ou o
  caso veio de uma semente rotativa (`--rotating-seed`), uma instância que
  ninguém viu durante o desenvolvimento;
- **live**: uma suíte live roda o teste (`usage-regressions`: problemas achados
  em sessões reais);
- **regression**: uma suíte de regressão roda o teste (`regression`,
  `regression-x11`, `pr`, `after-release`);
- **development**: o resto.

Um teste de `src/intelligence/renewal.rs` falha se uma suíte passar a rodar
um teste reservado: ele vira development, e outro entra no lugar.

O generalization gap é conhecido (regression + development) menos inédito
(holdout), em conclusão, com IC de Newcombe. O nível mistura dificuldade com
overfitting. A mudança entre duas versões do Harness do mesmo modelo, nos
testes (e tipos de caso) que as duas rodaram, separa os dois: conhecido sobe,
inédito cai e o aumento do gap fica acima de zero no IC (MOVER) é o sinal de
ajuste ao benchmark.

```jsonc
"renewal": {
  "sets": [{"set": "regression" | "development" | "holdout" | "live",
            "scenarios": 22, "runs": 5038, "success": Rate, "score_mean": 95.1,
            "newest": "2026-12-17"}],              // dia da execução mais nova com run no conjunto
  "generalization_gap": {"known": Rate, "unseen": Rate,
                         "gap": -0.014, "low": -0.067, "high": 0.076} | null,
                                        // só os sujeitos que rodaram os dois lados
  "subjects": {"deepseek/deepseek-flash · harness 1.23.2": {"sets": [...], "generalization_gap": {...} | null}},
  "overfitting": [{"model": "deepseek/deepseek-flash", "previous": "1.22.0", "current": "1.23.2",
                   "scenarios": 23,                // testes × tipo de caso em comum
                   "known_change": 0.03, "unseen_change": -0.05,
                   "gap_change": 0.08, "low": 0.01, "high": 0.15,
                   "signal": true}],               // o par de versões mais novo de cada modelo
  "holdout": {"renewed": "2026-12-17", "age_days": 1, "max_age_days": 90, "max_exposures": 10,
              "scenarios": 8, "exposures": {"insert_record": 1},   // execuções que rodaram cada reservado
              "stale": false},                     // mais velho que o limite: renovar
  "graduations": [{"scenario": "...", "from": "holdout", "to": "development",
                   "reason": "read in 10 executions: ..."}],
                                        // holdout → development: lido em max_exposures execuções;
                                        // live → regression: 5+ runs, todos concluídos, em 2+ versões
  "saturated": [{"scenario": "...", "set": "development", "runs": 240, "subjects": 9}]
                                        // development com 30+ runs de 2+ sujeitos, todos com 100: não mede
                                        // mais melhora (uma regressão existe para passar, então fica de fora)
}
```

Leitura em 18/12 (deepseek-flash; campanhas locais `aa`, `cases`, holdout e
live, mais a mesma campanha de casos e holdout com harness 1.22.0, e os E2E
do Release Control):

| | conhecido | inédito | gap |
|---|---|---|---|
| harness 1.22.0 | 91,0% (282/310) | 91,7% (88/96) | −0,7 pp (IC −6,2 a +7,0) |
| harness 1.23.2 | 90,3% (482/534) | 89,6% (86/96) | +0,7 pp (IC −4,8 a +8,7) |
| 1.22.0 → 1.23.2, 56 testes × tipo de caso em comum | −0,7 pp | −2,1 pp | +1,4 pp (IC −8,1 a +11,1), sem sinal |

Live: 5 de 5 (usage_turn_limit_after_failed_runner). Saturados em
development: kanban_c1_foundation e kanban_c2_persistence. Com 96 runs
inéditos por versão, o IC da mudança do gap tem ±10 pp: só um ajuste grande
ao benchmark apareceria. O Autonomy Horizon (§5) já mostra o outro lado da
renovação: a suíte não chega ao horizonte do modelo, e faltam tarefas mais
longas e mais difíceis.

## 7. `field`: verde × uso real depois de cada release

`scripts/field_history.py <checkout de iii-hq/workers> <saída>` lista cada
release do Harness (as tags `harness/v*`, com data e próxima release) e os
bugs reais que ela certamente teve: os de `config/lab/historical-regressions.json`
cuja correção saiu na release seguinte. `--observed <arquivo>` acrescenta a
telemetria do produto por versão, exportada do PostHog:
`{"1.23.1": {"sessions": n, "turns": n, "failed_turns": n, "cost_usd": x}}`.
`insights --field <saída>` lê os E2E contra esse histórico:

- **E2E da release**: a recomendação de release (`release::assess`) contra a
  release anterior que o mesmo modelo rodou; ship é verde, hold é vermelho,
  cannot tell fica nulo;
- **cada bug** na sua release: `caught` se um run dos seus testes perdeu um
  dos seus critérios (qualquer falha, quando ele não nomeia nenhum),
  `escaped` se os testes rodaram e nenhum perdeu, `untested` se não rodaram
  nessa release;
- **observado vermelho**: a release teve um bug real, ou a taxa de falha da
  telemetria subiu acima do IC da release anterior. **Verde** só com
  telemetria e sem nenhum dos dois. Sem telemetria, uma release sem bug
  registrado é `unobserved`, nunca verde.

```jsonc
"field": {                              // presente com insights --field
  "source": "iii-hq/workers harness tags and config/lab/historical-regressions.json",
  "releases": [{                        // as que têm run de E2E, bug real ou telemetria
    "version": "1.11.5", "date": "2026-12-02",
    "e2e": {"model": "deepseek/deepseek-flash", "executions": 5, "runs": 273, "success": Rate,
            "score_mean": 97.1, "cost_per_run_usd": 0.01,
            "previous": "1.11.3", "recommendation": "ship" | "hold" | "cannot_tell",
            "green": true | false | null} | null,
    "bugs": [{"id": "description-ends-turn", "title": "...", "critical": true,
              "category": "false_success", "scenarios": ["persistent_state", "shell_coder_sandbox"],
              "runs": 22, "completed": 22, "on_criteria": 0,
              "seen": "caught" | "escaped" | "untested"}],
    "observed": {"real_bugs": 4, "sessions": 1200, "failure_rate": Rate,   // os três últimos só com telemetria
                 "cost_per_turn_usd": 0.004, "green": false | true | null},
    "agreement": "agree_green" | "agree_red" | "escaped" | "blocked_without_cause" | "unobserved"
  }],
  "escaped": 1, "agree_red": 1, "agree_green": 0, "blocked_without_cause": 0,
  "bugs": {"total": 18, "caught": 0, "escaped": 5, "untested": 13, "critical_escaped": 4},
  "correlation": {"observed": "real_bugs" | "telemetry_success",   // Spearman
                  "completion": -0.02, "cost": 0.4 | null, "releases": 20} | null,
  "uncovered": [ /* os bugs com seen = escaped */ ]
}
```
