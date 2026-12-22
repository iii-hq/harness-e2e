# Rodada 3: fazer o Benchmark Health cumprir as metas

Em 18/12/2026, o Benchmark Health do PR #457 mostrava 2 das 8 metas medidas cumpridas: evidência completa e zero violação P0. O usuário pediu para fazer os passos 1 a 4 do plano abaixo, num PR novo a partir do #457. Os passos 5 (ampliar o catálogo de bugs e de mutações) e 6 (rotulagem humana) ficam para depois.

## Por que as metas falham

1. **O E2E não vê o problema.**
   - Passaram 10 bugs reais e 2 mutações.
   - Na maioria, o teste conclui com nota 100 com o bug ligado: ele confere o resultado final do modelo, mas não a propriedade que o bug quebra.
2. **A amostra é pequena para provar a meta.**
   - Uma meta só conta como cumprida quando o intervalo de Wilson de 95% inteiro passa dela.
   - Com zero erros, provar ≤ 5% exige umas 73 observações, e provar ≤ 1% exige umas 380.
3. **A leitura do Console.**
   - O falso sucesso do avaliador conta candidatos, não erros confirmados: 17/137.
   - O A/A conta 1 comparação, quando a frente 2 mediu 4 independentes e 19 divididas.

## Os passos desta rodada

1. **Ler certo no Console.**
   - O falso sucesso do avaliador conta só os erros confirmados: o agente de qualidade conhecida fez o papel dele, e a entrega estava errada. Os candidatos aparecem à parte.
   - O A/A conta todas as comparações: independentes e divididas, locais e do Release Control.
2. **Critérios novos, provados no lab.**
   - Cada bug e cada mutação que passou ganha um critério determinístico que lê a propriedade quebrada.
   - A prova é feita no Harness Lab (`HARNESS_LAB=<id>`): com o interruptor ligado, o teste fica vermelho pelo motivo certo; com ele desligado, fica verde.
   - Os testes com critérios novos entram na suíte que roda todo dia.
   - Bugs críticos: `description-ends-turn` (`persistent_state`), `cut-reply-ends-turn` (`truncated_call_guard`), `agent-forges-harness-events` (`dispatch_pipeline`) e `observer-sees-other-sessions` (`binding_contract_probe`).
   - Mutações críticas: `ignore_steering` (`steer_and_stop`) e `no_validation`, que hoje é pega pelo motivo errado (`validation_loop`).
   - Bugs não críticos: `observers-silent-after-dispose` e `running-turn-without-step` (`restart_recovery`), `reused-child-ignores-root` (`spawn_depth_cap`), `unknown-function-hits-gate` (`dispatch_pipeline`), `compaction-anchor-off-path` (`context_compaction`) e `transient-resumes-never-reset` (`router_fault_contract`).
3. **Campanha A/A.** Umas 73 comparações da mesma configuração consigo mesma, com o DeepSeek Flash, para medir o alarme falso com intervalo.
4. **Avaliador.**
   - Classificar cada candidato a falso sucesso.
   - Fechar cada buraco confirmado com um gate mais estrito.
   - Rodar umas 380 execuções dos agentes de qualidade conhecida, para medir o falso sucesso com intervalo.

## Resultado esperado

- Com os passos 1 a 3, ficam cumpridas 5 das 8 metas: evidência completa, zero P0, regressões históricas críticas, mutações críticas e alarme falso no A/A.
- Com o passo 4, se não sobrar erro confirmado, também o falso sucesso do avaliador: 6 de 8.
- As outras duas dependem de ampliar o catálogo para umas 73 regressões e umas 35 mutações, e de umas 73 execuções rotuladas por pessoas.
