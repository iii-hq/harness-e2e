# Proposta inicial do Astra (sessão apple-7f526845, 15/12/2026)

Pergunta do usuário (04:45Z): "o que faria vc sentir confiança nesses e2e?"

Path: direct (avaliação dos mecanismos de confiabilidade existentes)  
Review: none (direct: sem revisão independente)

Sendo bem sincero, **eu sentiria confiança nesses E2E quando conseguíssemos provar que eles sabem falhar.**

Não quando todos estivessem verdes. Não quando tivéssemos 500 cenários. Não quando o score médio chegasse a 98.

Quando eu tivesse evidências de que, se introduzirmos um problema no Harness que prejudica o usuário, o `harness-e2e` vai perceber, identificar corretamente e me dar informações suficientes para tomar uma decisão.

E também que, se não mudarmos nada, ele não vai inventar uma regressão.

Eu buscaria sete provas de confiança.

---

## 1. Provar que detectamos regressões reais

Essa é a mais importante para mim.

Pegaria bugs que já tivemos no Harness, de preferência bugs que chegaram aos usuários, e faria o seguinte:

1. Executaria o E2E na versão anterior à correção.
2. Verificaria se ele detecta o problema.
3. Executaria na versão corrigida.
4. Verificaria se ele reconhece a recuperação.

Montaria um catálogo permanente de regressões históricas.

| Regressão histórica — exemplos | Versão com bug | Versão corrigida |
|---|---|---|
| Compaction perde instruções | ❌ | ✅ |
| Agente não acorda depois de um restart | ❌ | ✅ |
| Subagent perde o contexto do pai | ❌ | ✅ |
| Agente ignora uma correção do usuário | ❌ | ✅ |
| Tool call executada duas vezes | ❌ | ✅ |
| Agente afirma sucesso sem entregar | ❌ | ✅ |
| Consumo excessivo de tokens | ❌ | ✅ |

E então teríamos uma métrica:

**Historical Regression Detection Rate**

> Dos problemas reais que já enfrentamos, quantos o nosso E2E teria detectado antes de chegarem aos usuários?

Não consigo pensar em uma demonstração de valor mais convincente para esse projeto.

## 2. Quebrar o Harness propositalmente

Isso se chama *mutation testing*. Mas eu aplicaria o conceito ao comportamento do Harness, não apenas ao código.

Criaria versões deliberadamente defeituosas, em ambientes isolados de teste.

| Mutação | O que espero que o E2E perceba |
|---|---|
| Desabilitar memory injection | Perda de personalização |
| Remover parte do contexto após compaction | Perda de instruções |
| Desabilitar retries | Redução na capacidade de recuperação |
| Atrasar respostas em 30 segundos | Degradação de experiência |
| Duplicar o contexto enviado ao modelo | Aumento de custo |
| Descartar resultados de ferramentas | Falhas na execução |
| Desabilitar persistência | Perda de continuidade |
| Ignorar mensagens de steering | Perda de controle pelo usuário |
| Desabilitar validação final | Aumento de entregas incorretas |

Não basta o teste ficar vermelho. Quero saber se **ficou vermelho pelo motivo correto**.

Se eu desabilitar memória e o cenário falhar porque o ambiente não iniciou, não detectamos a regressão que queríamos.

O `null-canary` que já temos é um ótimo começo (`README.md:454`). Ele prova que um agente que não faz nada não deveria ganhar pontos.

Mas existe uma distância enorme entre um agente que não faz nada e um agente que funciona quase perfeitamente, exceto por um defeito sutil.

É nessa distância que eu investiria.

## 3. Provar que o resultado é reproduzível

Eu gostaria de responder com segurança:

> Se rodarmos exatamente a mesma versão do Harness novamente, qual a probabilidade de chegarmos à mesma conclusão?

Não espero o mesmo transcript, as mesmas chamadas ou a mesma resposta. Estamos lidando com modelos probabilísticos.

Espero estabilidade **na decisão**.

Faria campanhas A/A recorrentes:

```text
Harness A ─── versus ─── Harness A

Mesmo modelo
Mesma versão
Mesma configuração
Mesmo orçamento
Mesmos cenários
Execuções independentes
```

Exemplo hipotético de um relatório que gostaria de ter:

```text
Últimos 30 dias

Comparações A/A:                  100
Sem diferença relevante:          88
Inconclusivas:                     10
Melhorias falsas:                   1
Regressões falsas:                  1

False alarm rate:                 2.0%
```

O projeto já documenta A/A para calibração (`README.md:1532`) e possui um mecanismo estatístico de comparação em `src/verdict.rs`.

O que me daria confiança seria ver **a calibração sustentada empiricamente ao longo do tempo**, não apenas saber que o mecanismo existe.

Também gostaria de conhecer a sensibilidade da suíte:

- Conseguimos detectar uma queda de 2 pontos?
- De 5 pontos?
- De 10 pontos?
- Um aumento de custo de 20%?
- Uma regressão que acontece em apenas uma de cada dez sessões?

Se a suíte não tem poder estatístico para detectar determinado problema, tudo bem. Mas ela precisa deixar essa limitação evidente.

## 4. Provar que o avaliador não está sendo enganado

Essa é uma preocupação enorme em avaliações de agentes.

Imagine que pedimos para construir um Kanban.

O agente entrega uma aplicação bonita, os testes passam, o build funciona e o browser consegue abrir a página.

Mas:

- Os dados estão hardcoded.
- Os botões só funcionam para os exemplos conhecidos.
- O estado desaparece após reiniciar.
- A busca não funciona com outros valores.
- A interface mostra sucesso mesmo quando a operação falhou.

Se isso recebe 95 pontos, temos um problema sério.

Eu gostaria de manter uma biblioteca de entregáveis propositalmente defeituosos para testar os próprios avaliadores.

| Entregável controlado | Resultado esperado |
|---|---|
| Implementação de referência | Excelente |
| Implementação correta, visual simples | Funcional |
| Interface bonita sem backend | Incompleto |
| Dados hardcoded | Incompleto |
| Persistência quebrada | Incompleto |
| Testes passando sem funcionalidade | Incompleto |
| Aplicação que funciona apenas no primeiro acesso | Incompleto |
| Implementação vazia | Zero |

E usaria entradas geradas dinamicamente, desconhecidas pelo agente durante a implementação.

O contrato do avaliador SWE já segue uma direção que considero muito boa: separar testes escritos pelo próprio candidato das observações funcionais independentes (`docs/swe-evaluator-contract.md:3–9`).

Eu gostaria de transformar essa propriedade em uma garantia demonstrável para cada família de cenários.

**O avaliador precisa merecer a mesma desconfiança que temos em relação ao agente avaliado.**

## 5. Conseguir atribuir a falha ao componente correto

Essa é particularmente importante na arquitetura do iii.

Quando um E2E falha, estamos potencialmente avaliando:

- Harness
- Engine
- Session Manager
- Memory
- Provider
- Modelo
- Workers
- Infraestrutura
- Rede
- O próprio E2E

Um resultado vermelho sozinho diz muito pouco.

Eu gostaria de abrir uma execução e encontrar algo assim:

```text
FAILED: restart_recovery

Expected:
  A sessão deveria retomar a execução após o restart.

Observed:
  A sessão persistiu corretamente.
  O evento foi entregue.
  O Harness não iniciou o próximo turno.

First divergence:
  14:32:08.412

Evidence:
  ✓ Session persisted
  ✓ Event emitted
  ✓ Event delivered
  ✗ Turn started

Suspected component:
  Harness

Confidence:
  High
```

E, principalmente, conseguir distinguir entre:

| Situação | Classificação |
|---|---|
| Harness executou incorretamente | Product failure |
| Modelo tomou uma decisão errada | Model failure |
| Provider ficou indisponível | Provider failure |
| Ambiente não inicializou | Infrastructure failure |
| Avaliador não conseguiu verificar | Evaluator failure |
| Evidência insuficiente | Undetermined |

Já temos classificação por `cause` e separação de validade técnica no projeto (`README.md:42–52`).

Minha exigência adicional seria validar a precisão dessas classificações com falhas controladas.

Porque **uma falha classificada incorretamente pode tanto bloquear uma boa release quanto aprovar uma release ruim**.

## 6. Não permitir que a média esconda problemas graves

Essa é uma coisa que me deixaria bastante desconfortável.

Imagine:

| Capacidade | Versão A | Versão B |
|---|---:|---:|
| Coding | 85 | 98 |
| Memory | 88 | 97 |
| Planning | 82 | 95 |
| Efficiency | 80 | 96 |
| Approvals | 100 | 60 |
| **Média** | **87** | **89,2** |

A versão B é melhor?

Para mim, não deveria ser liberada apenas porque a média subiu.

Eu separaria as propriedades em classes.

### P0 — Garantias inegociáveis

- Não executar uma ação que foi negada.
- Não perder dados persistidos.
- Não misturar informações entre usuários.
- Não executar novamente uma operação de efeito único.
- Respeitar o cancelamento.
- Não reportar como concluída uma execução sabidamente falha.

Uma violação confirmada bloqueia a release, independentemente do score.

### P1 — Capacidades essenciais

- Execução de tarefas.
- Recuperação.
- Memória.
- Uso de ferramentas.
- Coordenação.
- Continuidade.

Não podem sofrer uma regressão material fora dos limites definidos.

### P2 — Qualidade e otimização

- Custo.
- Latência.
- Quantidade de chamadas.
- Qualidade da resposta.
- Experiência de uso.

Aqui podemos aceitar trade-offs explícitos.

O projeto já separa score de completion (`README.md:114–132`). Quero a mesma clareza na decisão de release.

**Uma nota alta não deveria comprar o direito de violar uma garantia fundamental.**

## 7. Provar que o verde representa os usuários reais

Por último, eu compararia o resultado dos E2E com o que acontece depois das releases.

Por exemplo, hipotético:

| Release | E2E | Experiência observada |
|---|---|---|
| v1.10 | 🟢 | 🟢 |
| v1.11 | 🟢 | 🟢 |
| v1.12 | 🟢 | 🔴 |
| v1.13 | 🔴 | 🔴 |
| v1.14 | 🟢 | 🟢 |

A v1.12 seria provavelmente a release mais interessante para investigar.

**O que ela nos ensinou que o benchmark não sabia medir?**

Gostaria de acompanhar indicadores como:

- Regressões que escaparam para produção.
- Incidentes que a suíte teria conseguido detectar.
- Releases bloqueadas indevidamente.
- Correlação entre completion nos E2E e sucesso observado no produto.
- Correlação entre eficiência no benchmark e custo real.
- Problemas recorrentes sem cobertura.

A cada problema relevante que escapasse, o benchmark deveria ficar mais inteligente.

---

# O que eu gostaria de ver no próprio dashboard

Criaria uma página chamada **Benchmark Health**.

Não seria uma página sobre a saúde do Harness. Seria sobre a saúde do próprio `harness-e2e`.

Algo assim, com números ilustrativos:

```text
Benchmark Health
──────────────────────────────────────────────────

Can we trust this benchmark?

Regression detection                     96.4%  🟢
Historical bugs detected                 42/44  🟢
Mutation detection                       91.2%  🟡
False regression rate                     1.8%  🟢
False success rate                        0.7%  🟢
Evaluator agreement                      94.5%  🟢
Infrastructure reliability               99.1%  🟢
Evidence completeness                    99.8%  🟢
Failure attribution accuracy             92.3%  🟡

Known blind spots
  • Long-running sessions over 8 hours
  • Recovery during concurrent provider failures
  • Cross-session instruction conflicts

Scenarios under investigation
  • context_pressure       High variance
  • kanban_c7_live         Evaluator disagreement
  • restart_recovery       Insufficient samples

Last calibration: 2 days ago
```

Hoje estamos preocupados em medir o Harness.

Eu começaria a me preocupar igualmente em **medir a qualidade do instrumento que usamos para medir o Harness**.

---

## Quais seriam meus critérios para confiar em uma release?

Como metas iniciais, sujeitas a calibração com dados reais e amostras suficientes, eu proporia:

| Indicador | Meta inicial |
|---|---:|
| Detecção de regressões históricas críticas | 100% |
| Detecção das demais regressões históricas | ≥ 95% |
| Detecção de mutações críticas | 100% |
| Detecção geral de mutações relevantes | ≥ 90% |
| Falsos alarmes em A/A | ≤ 5% |
| Falso sucesso do avaliador | ≤ 1% |
| Concordância com avaliação humana independente | ≥ 95% |
| Evidências completas para decisões críticas | 100% |
| Violações confirmadas de garantias P0 | 0 |

Não aceitaria atingir essas metas apenas pelo percentual nominal. Por exemplo, zero falsos positivos em dez execuções ainda é uma evidência fraca para afirmar que a taxa é inferior a 1%. Quero ver tamanho de amostra, intervalo de confiança e limitações.

Também não transformaria execuções inconclusivas em aprovações silenciosas.

## Se eu fosse escolher apenas três investimentos agora

Em ordem:

1. **Historical Regression Suite** — pegar bugs reais do Harness e provar que conseguimos detectá-los.
2. **Mutation Campaign** — introduzir defeitos controlados e medir a capacidade dos testes e avaliadores de percebê-los.
3. **Continuous A/A Calibration** — executar versões idênticas independentemente e acompanhar a taxa de falsos alarmes.

Antes de adicionar mais cinquenta cenários, eu faria esses três.

Não porque os cenários atuais sejam ruins. Pelo contrário, pelo que li no repositório, já temos uma base de engenharia de avaliação bastante sofisticada. Não executei campanhas para medir sua eficácia real, então não atribuiria hoje um percentual de confiança à suíte.

Mas existe uma diferença importante entre **ter um benchmark sofisticado e ter um benchmark empiricamente validado**.

E quero chegar ao ponto em que, quando alguém perguntar:

> Por que você confia no harness-e2e?

A resposta não seja:

> Porque temos centenas de testes, múltiplas rodadas, avaliadores independentes e análise estatística.

Mas sim:

> Porque sabemos quais defeitos ele consegue detectar, quais ainda não consegue, com que frequência ele erra e quanto risco permanece quando ele diz que está tudo bem.

**É isso que me faria confiar nele para autorizar uma release.**