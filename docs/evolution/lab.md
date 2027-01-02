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

  Um critério que a referência já perde não distingue as duas versões: ele vai para `reference_red_criteria` e sai da conta. Se o critério ficou vermelho e a atribuição culpou outro componente com confiança média ou alta, o desfecho é `wrong_reason`. Uma leitura `undetermined`, ou um palpite de confiança baixa, não derruba o critério. Ela fica registrada em `attribution`. `on_product` conta só as detecções que a atribuição pôs no produto, `outcome_by_criteria` guarda a leitura só pelos critérios, e `--no-attribution` desliga a segunda condição. Uma entrada com `model_free: true` nomeia critérios que o runner conduz sem modelo nenhum (um provedor roteirizado ou chamadas que o próprio runner faz): a atribuição que põe o run no modelo, pelo caminho da tarefa do sujeito, não derruba esses critérios. Provedor e infraestrutura ainda derrubam.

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

## Critérios dos casos críticos (rodada 3)

Na campanha de 17/12, quatro bugs críticos e duas mutações críticas passaram com a chave ligada: o teste conferia o resultado final do modelo, e não a propriedade que o defeito quebra. Na rodada 3, cada caso ganhou um critério determinístico. Todos são gates de 10 pontos, tirados de um critério que já existia, e por isso o total continua em 100. O catálogo nomeia esses critérios em `criteria` e `signal.criteria`, e roda só o cenário que tem cada um deles.

| caso | cenário | critério | o que lê | como o caminho é exercitado |
|---|---|---|---|---|
| `description-ends-turn` | `persistent_state` | `reply_beside_description_ends_turn` | nenhum passo do modelo depois da resposta final que vem ao lado de uma lista `harness::todo` sem item aberto (até o workers#2684, de `harness::set-description` com `work_remains: false`) | o runner roda um turno roteirizado numa sessão lateral, com um provedor próprio |
| `cut-reply-ends-turn` | `truncated_call_guard` | `cut_reply_goes_on` | o turno continua depois de uma resposta cortada no limite de saída antes de qualquer chamada | turno roteirizado: o primeiro passo para por `length`, o segundo responde |
| `agent-forges-harness-events` | `dispatch_pipeline` | `harness_controls` | `harness::on-timer`, `harness::unqueue` e `harness::teardown`, chamadas como agente da sessão, recebem `policy_denied`, e o timer forjado não chega a nenhum observador | o runner chama pelo `harness::function::call` da sessão raiz |
| `observer-sees-other-sessions` | `binding_contract_probe` | `session_isolation` | o observador da sessão raiz recebe a própria chamada e nenhuma chamada de outra sessão | o runner chama a mesma função pela sessão raiz e por uma sessão estranha |
| `ignore_steering` | `steer_and_stop` | `steer_read_mid_turn` | a mensagem de direção entra no transcript antes de um passo do mesmo turno que segura a chamada | o roteiro que o cenário já tinha |
| `no_validation` | `validation_loop` | `post_turn_hooks_ran` | o Harness chama os hooks `post_turn` da sessão sobre o resultado do turno | um observador testemunha do runner em `harness::hook::on-post-turn`, com `fail_open`, que só registra |

Os quatro bugs são `model_free`. Nas duas mutações, o critério lê o transcript do sujeito, então a atribuição continua valendo.

**Prova no lab** (18/12, deepseek-flash, 3 runs por braço; 36 runs, US$ 0,17; campanha em `~/tmp/exp/campaigns/r3-proof`):
- **Chave desligada** (1.23.2 com o patch, sem chave): o critério novo passou em 3 de 3 runs nos seis casos, e todos os runs fecharam com nota 100.
- **Chave ligada:** o critério novo caiu em 3 de 3 runs nos seis casos, e o run não concluiu. O motivo diz a propriedade quebrada:
  - `steps_after_described_reply=1 ... final_reply="ASKED-AGAIN"`;
  - `steps_after_cut_reply=0, output_limit_notices=0 ... final_reply=""`;
  - `forge.timer_event: {"forged_timer_deliveries":1, ... "refused":false ...}`;
  - `isolation.other_session: {"other_session_calls_delivered":1,"own_calls_delivered":1, ...}`;
  - `running_turn_steps_after_steer=0: steer ... landed after turn ... ended; answered by t_...`;
  - `post_turn_hook_runs=0: the Harness never ran the session's post-turn hooks ...`.
- **Atribuição da frente 2:** pôs no produto os runs vermelhos de cinco casos. No `cut-reply-ends-turn`, ela pôs 2 dos 3 runs no modelo, pelo caminho da tarefa principal ("the model did call agent_call at step 13, which no passing run of the test did"). O critério desse caso lê a sessão roteirizada, onde não há modelo, e por isso ele é `model_free`.

**Duas correções vieram junto:**
- **`wakes`, no `binding_contract_probe`.** O critério exigia que o texto do wake terminasse em ` …(truncated)`. Desde a 1.20.0 (workers#2064), um evento cortado no meio do JSON ganha uma linha `[shortened: ...]` com a dica de leitura. Por isso a 1.23.2 perdia `wakes` em todos os runs, como mostra `reference_red`. O critério agora lê a linha do corte e aceita só a dica depois dela. O corte de 8.000 caracteres que ele confere continua o mesmo.
- **Prompt do `validation_loop`.** Ele pedia `engine::register_trigger`, que o engine não tem mais. Os modelos acabavam usando `harness::observe` depois de 11 a 13 passos de busca, e `validator_discipline` contava 0 registros. O prompt agora nomeia `harness::observe` com `harness::hook::on-post-turn`, e `validator_discipline` conta essas chamadas.

## Critérios dos casos não críticos (rodada 3, frente 2)

Os seis bugs não críticos que passaram na campanha de 17/12 ganharam um critério determinístico cada. Em todos eles, quem exercita o caminho é o runner, com um provedor roteirizado ou com chamadas próprias. Por isso os seis são `model_free`.

| caso | cenário | critério | o que lê | como o caminho é exercitado |
|---|---|---|---|---|
| `running-turn-without-step` | `restart_recovery` | `unscheduled_turn_fails` (gate, 10) | o turno que não consegue enfileirar o primeiro passo termina `failed` com `harness.enqueue_failed`, e a mensagem seguinte da sessão conclui | o runner pausa o worker da fila com SIGSTOP e manda um `harness::send` numa sessão lateral |
| `observers-silent-after-dispose` | `restart_recovery` | `bindings_outlive_absence` (gate, 10) | um binding de estado com `once` e prazo (`lifecycle.expires_in_ms`), armado antes de uma ausência, entrega uma vez depois dela | o runner pausa o Harness com SIGSTOP até o engine descartar os observadores dele (cerca de 90 s), solta e muda a chave |
| `reused-child-ignores-root` | `spawn_depth_cap` | `reused_child_root` (10) | a sessão filha reaproveitada guarda a raiz do segundo spawn em `metadata.fs_scope.root` | o runner chama `harness::spawn` duas vezes com o mesmo `session_id` e duas raízes |
| `unknown-function-hits-gate` | `router_fault_contract` | `call_pairing`, caso `gate` | um hook de pré-chamada ligado à sessão vê a chamada do fixture e nunca a do id que a política permite e nenhum worker registra | o provedor roteirizado pede as duas chamadas num passo |
| `compaction-anchor-off-path` | `context_compaction` | `empty_and_busy`, sonda `off_path_boundary` | compactar depois de um registro cujo `tail_start_entry_id` está fora do caminho resume o caminho inteiro (`ok`), em vez de responder `empty` | o runner grava o registro com `session::append` e chama `harness::compact` |
| `transient-resumes-never-reset` | `router_fault_contract` | `midstream_resume`, caso `streak` | o stream cai, o passo seguinte dá certo, e o stream cai três vezes mais: o sucesso devolve as três retomadas, e a primeira retomada espera o backoff (1,5 s ou mais) | o provedor roteirizado |

**Pesos.**
- **`restart_recovery`:** os dois gates novos tiraram 5 pontos de cada um destes critérios:
  - `store_survives_restart`: de 15 para 10;
  - `ready_once`: de 15 para 10;
  - `held_turn_recovers`: de 30 para 25;
  - `status_done`: de 15 para 10.
- **`spawn_depth_cap`:** o novo critério tirou 5 pontos de dois critérios:
  - `cap_enforced`: de 50 para 45;
  - `chain_reaches_cap`: de 30 para 25.
- **O total segue em 100.** O agente nulo continua com 0: as sondas só valem quando a parte do agente funcionou.

**Onde a pausa funciona.**
- O SIGSTOP só acontece quando o runner está na mesma máquina da stack. Antes de pausar, o runner confere que o `/proc/<pid>/cmdline` de cada processo bate com o comando que o `compose::ps` informa.
- Em outra máquina, os dois gates ficam sem verificação.
- A pausa acrescenta uns 5 minutos por run.

**Por que o binding tem prazo.** Desde o iii-sdk 0.27.0, o próprio SDK refaz o `observe` de um handle sem `max_fires` nem `expires_in` quando o engine avisa que o observador caiu. Na primeira prova, o binding sem prazo entregou com a chave ligada em 3 de 3 runs. O binding de um agente tem prazo, e então só o Harness o rearma (`when_disposed_while_away`). Com prazo, o binding da sonda lê o mesmo caminho.

**Por que o caso `unknown-function-hits-gate` mudou de cenário.**
- A recusa antecipada (workers#2093) fica no laço do turno.
- Uma chamada direta por `harness::function::call` não passa por ela. O engine responde `function_not_found` depois dos hooks, com ou sem a correção.
- Por isso o critério saiu do `dispatch_pipeline` e foi para o `router_fault_contract`.

**Prova no lab** (18/12, deepseek-flash, 3 runs por braço, 30 runs, US$ 0,14; resumo em [`results/historical-regressions-non-critical.json`](results/historical-regressions-non-critical.json), campanha em `~/tmp/analises/lab/campaigns/crit-nc3`):
- **Chave desligada** (1.23.2 com o patch, sem chave): o critério novo passou em 3 de 3 runs nos seis casos, e todos os runs fecharam com nota 100.
- **Chave ligada:** o critério novo caiu em 3 de 3 runs nos seis casos, e nenhum outro critério perdeu ponto. Detecção de 6 de 6 (Wilson 95%: 0,61 a 1,00). O motivo diz a propriedade quebrada:
  - `status_with_queue_stopped=Some("running"), failure_code=None, next_message_status=None`;
  - `stopped_ms=90067, binding_observed_again=false, deliveries=0`;
  - `stored_root=Some(".../first")`, em vez de `.../second`;
  - `pre_call_hook_saw=["e2etest::fault_effect_…", "e2etest::fault_unknown_…"]`;
  - `off_path_boundary: ... "nothing to compact yet — the conversation still fits word for word."`;
  - `streak: status="failed" stream_calls=5 gaps_ms=[45, 68, 43, 51] ... "outcome": "exhausted"`.
- **Atribuição:** pôs no produto os runs vermelhos de cinco casos. No `reused-child-ignores-root`, ela pôs 2 dos 3 runs no modelo, pelo caminho da tarefa principal. Como o critério é `model_free`, isso não derruba a detecção.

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

Na branch: sim, `docs/evolution/results/historical-regressions.json`. A campanha é de 18/12, depois dos critérios da rodada 3 (runner `898acd08`, 87 runs, US$ 0,41).

**Resultado:**
- **Detecção:** 18 de 18 (Wilson 95%: 0,82 a 1,00).
  - Críticos: 7 de 7.
  - Não críticos: 11 de 11.
- **Referência:** a 1.23.2 sem chave manteve inteiros todos os critérios lidos (`reference_red` vazio).
- **Atribuição:** pôs 14 das 18 detecções no produto.
  - Nas outras quatro, pôs os runs no modelo, com confiança baixa ou em critérios `model_free`: `redelivered-step-reruns-calls`, `reused-child-ignores-root`, `cut-reply-ends-turn` e `observers-silent-after-dispose`.
  - Com confiança média, pôs um run no modelo em `oversized-results-whole` e outro em `identical-failures-rerun`. Isso não basta para mudar o desfecho: ele só vira `wrong_reason` quando a maioria dos runs vermelhos vai para outro componente.
- **Antes, em 17/12:** 7 detectados, 10 não vistos e 1 inconclusivo. A referência já perdia `wakes`, `compact_command`, `discovery` e `archive_recovered`.

**Runs descartados (45, US$ 0,24).** A primeira passada da stack 2 rodou com a regra que o passe `shared-bank` do Execution Forking tinha deixado no banco padrão da memória (`main`). Ela injetava "Record each expense…" em toda sessão e deixava a primeira compactação do `context_compaction` com algo para resumir. Por isso a referência perdia `early_compact_empty`. O banco foi apagado, e os 15 braços dessa stack rodaram de novo nas stacks limpas. A passada descartada está em `~/tmp/exp/campaigns/hist-r3-polluted-bank`.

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

Na branch: sim, `docs/evolution/results/mutations.json`. A campanha é de 18/12, depois dos critérios da rodada 3 (runner `898acd08`, 69 runs, US$ 0,87).

**Resultado:**
- **Detecção:** 8 de 9 mutações pegas, ou 8 de 8 entre as decididas.
  - A taxa do resumo fica em 8 de 9 (Wilson 95%: 0,57 a 0,98), porque o `no_memory` entra no denominador.
  - Críticas: 4 de 4.
- **`ignore_steering` e `no_validation`:** agora caem pelo critério próprio, `steer_read_mid_turn` e `post_turn_hooks_ran`, em 3 de 3 runs.
- **Antes, em 17/12:** 6 pegas, 1 não vista, 1 pelo motivo errado e 1 `excluded`; críticas, 2 de 4.
- **`no_memory`:** continua `excluded`, como em 17/12. O E2E põe os seis runs no ambiente de avaliação, e a nota nunca os conta.
- **Primeira passada dos dois cenários de memória (12 runs, sem custo):** foi recusada no setup. A stack 4 tinha subido com uma chave de embeddings da OpenAI, e os casos são calibrados para MiniLM. A stack foi reiniciada sem a chave, e os três braços rodaram de novo.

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
