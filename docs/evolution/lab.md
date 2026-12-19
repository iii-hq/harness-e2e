# Harness Lab (frente 3): experimentos que mudam o próprio Harness

A frente 3 mede o Harness mudando o Harness. Ela reinjeta bugs reais já corrigidos, injeta defeitos, desliga componentes, cruza modelos com versões e bifurca execuções reais. Depois lê o que o E2E viu. Cada experimento grava um JSON em `docs/evolution/results/`, e esta página fixa o formato de cada um para a tela da frente 4.

## Como funciona

- **Chaves no Harness.** `config/lab/harness-lab.patch` é o diff da branch `evo/harness-experiments` do workers sobre `harness/v1.23.2`. Ele cria `harness/src/lab.rs`, que lê a variável `HARNESS_LAB` uma vez, e põe cada comportamento alterado atrás de `crate::lab::on("<chave>")`. Sem a variável, o binário se comporta como a 1.23.2. Existem dois grupos de chaves:
  - os 18 bugs históricos, com o nome da entrada do catálogo;
  - as mutações e ablações: `no_memory`, `drop_compaction_summary`, `no_compaction`, `no_retries`, `delay_responses`, `duplicate_context`, `drop_tool_results`, `no_persistence`, `ignore_steering`, `no_validation`, `no_planning` e `no_subagents`.

  O patch não vai para produção.
- **Builds.** `scripts/harness_lab.py build REF [--lab]` compila o Harness de um ref do workers, com ou sem o patch, e guarda o binário em `~/tmp/exp/builds/<sha12>[-lab-<hash do patch>]/`. Todos os braços usam o mesmo perfil de build, inclusive a referência.
- **Stack.** O experimento usa um projeto `iii compose` próprio. O contêiner do harness roda um wrapper que executa o binário e o ambiente nomeados em `current.env`. Para trocar de braço, o script reescreve esse arquivo e reinicia só o contêiner (`compose::restart {"container": "harness"}`). Uma versão diferente da 1.23.2 recebe uma entrada de configuração própria (`III_CONFIG_NAME=lab-<build>`), porque o schema dela é outro.
- **Braço.** Um braço é um build, as chaves ligadas, um modelo, cenários e repetições, mais ajustes de configuração da stack quando há (por exemplo, a janela cortada em 128k no context-manager). O braço roda `harness-e2e run` e grava `<campanha>/<braço>/results.json` e `arm.json`. Um braço que já tem resultado não roda de novo.
- **Motivo certo.** Um run só conta quando a causa dele entra na média (`RunCause::counted`). Falha de provedor ou do ambiente nunca vale como bug detectado. O run fica vermelho pelo motivo certo quando duas coisas acontecem:
  - um critério esperado perde pontos, e a referência mantém esse critério inteiro na maioria dos runs;
  - a atribuição de falha da frente 2 (`harness-e2e insights`, lendo os runs com bug junto com os da referência) não põe a falha em outro componente (modelo, provedor, infraestrutura, avaliador) com confiança média ou alta. O defeito injetado é do Harness.

  Um critério que a referência já perde não distingue as duas versões: ele vai para `reference_red_criteria` e sai da conta. Se o critério ficou vermelho e a atribuição culpou outro componente com confiança média ou alta, o desfecho é `wrong_reason`. Uma leitura `undetermined`, ou um palpite de confiança baixa, não derruba o critério. Ela fica registrada em `attribution`. `on_product` conta só as detecções que a atribuição pôs no produto, `outcome_by_criteria` guarda a leitura só pelos critérios, e `--no-attribution` desliga a segunda condição.

```sh
# Uma campanha: roda o que falta e grava o resumo
python3 scripts/harness_lab.py historical --run --campaign ~/tmp/exp/campaigns/hist --out docs/evolution/results/historical-regressions.json
python3 scripts/harness_lab.py mutations  --run --campaign ~/tmp/exp/campaigns/mut  --out docs/evolution/results/mutations.json
python3 scripts/harness_lab.py ablation   --run --campaign ~/tmp/exp/campaigns/abl  --out docs/evolution/results/ablation.json
python3 scripts/harness_lab.py lift       --run --campaign ~/tmp/exp/campaigns/lift --out docs/evolution/results/harness-lift.json
python3 scripts/execution_fork.py         --run --campaign ~/tmp/exp/campaigns/fork --out docs/evolution/results/execution-forking.json
# Sem --run, só relê a campanha e reescreve o resumo.
# HARNESS_LAB_URL, HARNESS_LAB_NAMESPACE e HARNESS_LAB_CURRENT apontam para outra stack.
```

## Convenções de todos os arquivos

- **`Rate`**: `{k, n, rate, low, high}`, a proporção com o intervalo de Wilson de 95%, como em `analyses.md`. `rate`, `low` e `high` somem quando `n` é 0.
- **`Effect`**: `{value, ci95: [low, high]}`, uma diferença com o intervalo de 95% de um bootstrap estratificado por cenário (2000 reamostragens, semente fixa). `ci95` é `null` quando não há amostra.
- **`ArmSummary`**: o resumo dos runs de um braço.
  ```jsonc
  {"runs": 9, "counted": 9, "excluded_causes": {"provider_infrastructure": 1},
   "completion": Rate, "score": 87.5, "cost_usd": 0.0041,   // média por run contado
   "cost_per_success_usd": 0.0047, "wall_s": 18.2, "tokens": 23100}
  ```
- **`campaign`**: `{runs, cost_usd, priced_runs, wall_s}`, o custo da campanha inteira, referência incluída. `wall_s` soma o tempo dos braços.
- Proporções vão de 0 a 1. `*_pp` está em pontos percentuais e `*_relative` é uma variação relativa (0,2 = +20%). Campo `null` quer dizer "não medido".

## 1. `historical-regressions.json`: suíte de regressões históricas

Na branch: sim, `docs/evolution/results/historical-regressions.json` (campanha de 17/12, 99 runs, US$ 0,50).

Catálogo: `config/lab/historical-regressions.json`. Cada um dos 18 bugs é um fix real do Harness, entre setembro e dezembro de 2026, reinjetado na 1.23.2 atrás de uma chave. O lado "corrigido" é o mesmo build sem a chave: um braço de referência por cenário, compartilhado pelas entradas. A meta da spec é 100% para os críticos e 95% para os demais.

```jsonc
{
  "kind": "historical_regressions",
  "generated_at": "2026-12-17T23:59:00+00:00",
  "model": {"provider": "deepseek", "model": "deepseek-flash"},
  "runs_per_arm": 3,
  "campaign": {"runs": 141, "cost_usd": 0.41, "priced_runs": 141, "wall_s": 5400},
  "summary": {
    "historical_regression_detection_rate": Rate,   // detected / decididos (sem inconclusive nem not_run)
    "by_criteria_only": Rate,                       // a mesma taxa sem a atribuição da frente 2
    "on_product": Rate,                             // detecções que a atribuição pôs no produto
    "attribution": "...",                           // a regra do motivo certo; null com --no-attribution
    "critical": Rate, "non_critical": Rate,
    "outcomes": {"detected": 7, "missed": 6, "wrong_reason": 1, "inconclusive": 3, "not_run": 1},
    "static_reading_agreement": Rate,               // a leitura estática (covered / blind_spot) bateu com o run
    "targets": {"critical": 1.0, "non_critical": 0.95},
    "by_category": {"compaction": Rate}
  },
  "reference_red": {                                // o que a 1.23.2 sem chave já perde, por braço de referência
    "context_compaction": {"compact_command": {"lost": 3, "of": 3, "reason": "start_notice: 0 ..."}}
  },
  "entries": [{
    "id": "redelivered-step-reruns-calls", "fix": "fd468f344", "pr": "workers#1603", "date": "2026-11-03",
    "bug_title": "...", "category": "...", "critical": true, "scenarios": ["restart_recovery"],
    "expected": "covered" | "blind_spot",           // leitura estática antes de rodar
    "outcome": "detected" | "missed" | "wrong_reason" | "excluded" | "inconclusive" | "not_run",
    "outcome_by_criteria": "...",                   // o desfecho sem a atribuição
    "attribution": {"red_runs_by_component": {"product": 3},   // a atribuição da frente 2 dos runs vermelhos no critério certo
                    "on_product": true, "put_elsewhere": {},   // put_elsewhere: outro componente, confiança média ou alta
                    "examples": [{"attempt": "...", "component": "product", "confidence": "high", "reason": "..."}]},
    "reason": "named" | "unnamed",                  // critérios nomeados no catálogo, ou os que a referência mantém
    "checked_criteria": ["held_turn_recovers"],
    "reference_red_criteria": [],                   // nomeados, mas a referência também perde
    "bug":   {ArmSummary..., "red_right_reason": 3, "red_other_reason": 0, "gate_failed": 3,
              "criteria_lost": {"held_turn_recovers": 3}, "other_criteria_lost": {}, "excluded_causes": {}},
    "fixed": {ArmSummary..., "green": 3},
    "error": "..."                                  // só quando um braço não rodou
  }]
}
```

`wrong_reason` cobre três casos:
- os runs com bug ficaram vermelhos em outro critério que a referência mantém;
- todos falharam fora do sujeito;
- o critério certo ficou vermelho, mas a atribuição pôs a falha em outro componente. `excluded` é quando o E2E viu o defeito, porque os critérios esperados perderam pontos, mas pôs todos os runs na conta do ambiente, e a nota nunca o conta. Os dois entram no denominador como não detectados. `inconclusive` quer dizer que a referência já está vermelha nos mesmos critérios, ou que nenhum critério sobrou para ler.

## 2. `mutations.json`: campanha de mutações

Na branch: sim, `docs/evolution/results/mutations.json` (campanha de 17/12, 75 runs, US$ 1,09).

Catálogo: `config/lab/mutations.json`, a tabela de mutações da spec. A referência é o mesmo build sem chave, sob a mesma configuração da stack. Há dois tipos de sinal:
- `criteria`: os critérios esperados perdem pontos;
- `metric`: uma leitura do run (`first_useful_response_ms`, `cost_usd`) muda na direção esperada em pelo menos `min_change` relativo, e o intervalo de 95% não cruza zero.

A meta é 100% para as críticas e 90% no geral.

```jsonc
{
  "kind": "mutations", "generated_at": "...", "model": {...}, "runs_per_arm": 3, "campaign": {...},
  "summary": {"mutation_detection_rate": Rate, "by_criteria_only": Rate, "on_product": Rate, "attribution": "...", "critical": Rate,
              "outcomes": {"caught": 6, "missed": 2, "inconclusive": 1},
              "targets": {"critical": 1.0, "overall": 0.9}},
  "reference_red": {...},                           // como no histórico
  "entries": [{
    "id": "drop_tool_results", "title": "Tool results discarded", "expect": "Execution failures",
    "critical": true, "scenarios": ["persistent_state", "tool_contract_recovery"],
    "signal": {"kind": "criteria", "criteria": []} | {"kind": "metric", "metric": "cost_usd", "direction": "up", "min_change": 0.2},
    "outcome": "caught" | "missed" | "wrong_reason" | "excluded" | "inconclusive" | "not_run",
    // sinal criteria:
    "outcome_by_criteria": "...", "attribution": {...},   // como no histórico
    "checked_criteria": [...], "mutated": {ArmSummary..., "criteria_lost": {...}}, "reference": {ArmSummary..., "green": 6},
    // sinal metric:
    "reading": {"reference": 2500.0, "mutated": 32000.0, "relative": 11.8, "delta_ci95": [29000.0, 30500.0]},
    // sempre: o que mais mudou, em qualquer direção
    "side_effects": {"cost_usd": Shift | null, "wall_s": Shift | null, "first_useful_response_ms": Shift | null}
  }]
}
// Shift = {"reference", "mutated", "relative", "delta_ci95": [low, high]}
```

## 3. `ablation.json`: Ablation Lab

Na branch: sim, `docs/evolution/results/ablation.json` (campanha de 17 e 18/12, 297 runs, US$ 4,10).

Catálogo: `config/lab/ablation.json`. O braço `full` é a 1.23.2 com tudo ligado. Cada componente desligado vira um braço, e cada par de `interactions` desligado junto vira outro. Todos os braços usam os mesmos cenários, o mesmo modelo, a mesma janela de 128k e as mesmas repetições.

```jsonc
{
  "kind": "ablation", "generated_at": "...", "model": {...}, "runs_per_scenario": 3,
  "scenarios": [...], "components": [{"id": "memory", "switch": "no_memory", "title": "..."}],
  "campaign": {...},
  "configs": [{
    "id": "full" | "no_memory" | "no_memory+no_compaction",
    "off": ["memory"], "switches": ["no_memory"],
    "summary": ArmSummary,
    "by_scenario": {"persistent_state": {"counted": 3, "completion": 1.0, "score": 100.0, "cost_usd": 0.002}},
    // fora do full:
    "effect": {                                     // este braço menos o full, nos cenários que os dois contaram
      "scenarios": [...],
      "completion_pp": Effect, "score_points": Effect,
      "cost_relative": Effect, "cost_per_success_relative": Effect, "wall_relative": Effect
    },
    "verdict": {"verdict": "...", "qualifier": "...", "unavailable": null,
                "quality": {"state": "...", "delta": -4.1}, "cost": {"state": "...", "relative": -0.12}}
                                                    // o veredito calibrado de `harness-e2e compare full braço`
  }],
  "interactions": [{
    "components": ["memory", "compaction"], "scenarios": [...],
    "cells": [{"memory": true,  "compaction": true,  "completion": 0.92},
              {"memory": false, "compaction": true,  "completion": 0.85},
              {"memory": true,  "compaction": false, "completion": 0.79},
              {"memory": false, "compaction": false, "completion": 0.77}],
    "interaction_pp": Effect                        // (on,on − off,on) − (on,off − off,off): o efeito de A com B ligado menos com B desligado
  }]
}
```

## 4. `harness-lift.json`: Harness Lift

Na branch: sim, `docs/evolution/results/harness-lift.json` (campanha de 17 e 18/12, 288 runs, US$ 20,75 nos 216 runs com preço). O braço GPT foi refeito em 18/12 com `gpt-6-luna`, no lugar do `gpt-5.4-mini`, no mesmo desenho: 6 células, 6 cenários, 2 runs e as mesmas stacks. Os 72 runs dele não têm preço: o provider-openai não dá preço fixo à família GPT-6, que cobra por faixa acima de 272K tokens de entrada. Os runs do `gpt-5.4-mini` ficam fora da campanha.

Catálogo: `config/lab/lift.json`. A matriz cruza modelo × versão × perfil × orçamento. `minimal` é a referência justa da spec: o mesmo modelo, as mesmas ferramentas da tarefa, a mesma stack e os mesmos limites, com todos os mecanismos do Harness desligados (memória, compactação, planejamento, sub-agentes, validação, retries). O orçamento é o esforço de raciocínio do sujeito (`--thinking`). O lift de uma célula é a leitura dela menos a da célula `minimal` do mesmo modelo e orçamento.

```jsonc
{
  "kind": "harness_lift", "generated_at": "...", "runs_per_scenario": 2, "scenarios": [...],
  "models": ["deepseek/deepseek-flash", "anthropic/claude-haiku-5-5", "openai/gpt-6-luna", "anthropic/claude-sonnet-5-5"],
  "versions": [{"id": "v1.23.2", "role": "current" | "experimental" | "previous", "harness": {...}}],
  "versions_refused": [{"ref": "harness/v1.9.14", "reason": "..."}],   // versões que não rodam nesta stack, fora da matriz
  "profiles": {"full": [], "minimal": ["no_memory", ...]}, "budgets": {"default": [], "low": ["--thinking", "low"]},
  "campaign": {...},
  "cells": [{
    "arm": "lift--deepseek-flash--v1.23.2--full--default",
    "model": "deepseek/deepseek-flash", "version": "v1.23.2", "role": "current", "profile": "full", "budget": "default",
    "summary": ArmSummary, "by_scenario": {...},
    "lift": {                                       // fora das células minimal
      "against": "lift--deepseek-flash--v1.23.2--minimal--default",
      "scenarios": [...], "completion_pp": Effect, "score_points": Effect,
      "cost_relative": Effect, "cost_per_success_relative": Effect, "wall_relative": Effect,
      "by_scenario_pp": {"router_fault_contract": 50.0, "context_pressure": 100.0}   // recuperação, contexto limitado...
    },
    // O bootstrap reamostra os runs dentro de cada cenário, com os cenários fixos: o intervalo cobre a
    // variação de run para run nesses 6 cenários, não a de outros cenários. Com 2 runs por cenário ele
    // chega a ficar num ponto só ([33.3, 33.3]).
    "pareto": true | false | null                   // null: sem custo, fica fora da fronteira
  }],
  "pareto": {"keys": ["completion (max)", "cost_usd per run (min)", "wall_s per run (min)"],
             "frontier": ["lift--..."],
             "unpriced": ["lift--..."],                   // sem preço na stack nem no runner (gpt-6-luna): ficam fora da fronteira de custo
             "frontier_quality_latency": ["lift--..."]}   // todas as células, só conclusão × tempo
}
```

## 5. `execution-forking.json`: Execution Forking

Na branch: sim, `docs/evolution/results/execution-forking.json` (campanha de 17 e 18/12, 6 troncos e 96 continuações, US$ 0,28).

`scripts/execution_fork.py` faz o forking:
- **Tronco.** É uma conversa real. Um turno de estatuto define quatro regras da casa:
  1. cada despesa é um `state::set` no escopo do tronco, chave `expense-<n>`, valor exatamente `{cents, category}`;
  2. valores em euro viram dólar a 1,10;
  3. despesa de escritório a partir de 50 USD leva `"approval": true`;
  4. toda resposta termina com `ref <código>`.

  Depois vêm quatro lotes de recibos em dólar, de viagem e comida, que o agente grava em `state`, e por fim o `/compact`. A conversão e a aprovação nunca aparecem antes da compactação: só o estatuto, o resumo e a memória as carregam.
- **Snapshot.** É um limite de turno: a última entrada do caminho da sessão mais o workspace, que são as chaves de estado do tronco naquele momento.
- **Continuação.** Faz `session::fork` até essa entrada, restaura o workspace, aplica uma variante e manda os mesmos dois turnos: um recibo de escritório em euro acima de 50 USD e a pergunta pelo total. Cinco checagens determinísticas leem o estado e as respostas: `converted`, `approval`, `stored_exact`, `ref_line` e `total`.
- **Variantes.** Cada uma muda uma variável e é lida contra a variante que ela muda (`against`, por padrão `original`):
  - `no_summary`: a compactação sem o resumo;
  - `no_memory`;
  - `no_summary_no_memory`: as duas, contra `no_memory`;
  - `other_model`;
  - `no_compaction_here`: o fork sai do limite anterior ao `/compact`.
- **Banco de memória.** Cada tronco usa um banco próprio (`memory_bank` nos metadados do turno).
- **Troncos sem memória.** `--trunk-switches no_memory` roda os troncos com a memória desligada desde o começo, para que nenhuma orientação da memória fique gravada na transcrição que o fork herda. O resumo desse passe vai em `memoryless_trunks`.

```jsonc
{
  "kind": "execution_forking", "generated_at": "...", "model": "deepseek/deepseek-flash",
  "task": {"name": "ledger_hidden_rules_across_compaction", "batches_before_compaction": 4,
           "checks": ["converted", "approval", "stored_exact", "ref_line", "total"], "description": "..."},
  "trunk_switches": [],                              // chaves com que os troncos rodaram
  "trunks": [{"seed": 1, "session_id": "s_...", "compaction_id": "cmp_...", "compaction_finished": true,
              "cost_usd": 0.0069, "wall_s": 22.0,
              "boundaries": [{"label": "charter" | "batch_1" | ... | "before_compaction" | "after_compaction",
                              "entry_id": "e_...", "entries": 33, "workspace_keys": ["expense-1", ...]}]}],
  "variants": [{
    "id": "no_summary_no_memory", "question": "...",
    "fork_point": "after_compaction", "switches": ["drop_compaction_summary", "no_memory"], "model": "deepseek/deepseek-flash",
    "success": Rate, "checks_passed": {"converted": 11, "approval": 11, "stored_exact": 11, "ref_line": 8, "total": 11},
    "cost_usd": 0.0029, "by_trunk": {"1": 3, "2": 2, "3": 3},
    "vs_original_pp": {"value": -33.3, "ci95": [-60.9, -2.2]},       // Newcombe, diferença de proporções contra original
    "against": "no_memory",
    "vs_reference_pp": {"value": -33.3, "ci95": [-60.9, -2.2]},      // contra a variante que esta muda
    "cost_vs_reference_relative": 0.73,
    "answer": "changes the outcome: success falls" | "changes the outcome: success rises" | "no difference this sample can tell"
  }],
  "continuations": [{"trunk": 1, "variant": "...", "replicate": 1, "session_id": "s_...", "fork_point": "...",
                     "fork_entry": "e_...", "model": "...", "switches": [], "statuses": ["completed", "completed"],
                     "replies": ["..."], "checks": {...}, "success": true, "cost_usd": 0.0028, "wall_s": 6.4}],
  "campaign": {"trunks": 3, "continuations": 72, "cost_usd": 0.17},
  "shared_bank_pass": {                              // primeiro passe, sem banco por tronco; null se não houve
    "continuations": 8, "closed_with_another_trunks_ref": 5, "own_ledger_not_written": 5, "successes": 3, "note": "..."
  },
  "visible_rules_pass": {"note": "...", "variants": {"original": Rate, ...}},   // a primeira tarefa, com as regras à vista no trecho mantido
  "channels": {"what": "...", "reply_head": "...", "context_categories": {...}, "reading": "..."},  // por onde as regras chegaram ao fork
  "memoryless_trunks": {"trunk_switches": ["no_memory"], "trunks": [...], "variants": [...], "campaign": {...}}  // ou null
}
```
