# Proposta inicial do Astra (sessão apple-7f526845, 15/12/2026)

Pergunta do usuário (04:49Z): "pensando em estado da arte, o que você adicionaria?"

Pensando em **estado da arte mesmo**, eu tentaria fazer do `harness-e2e` algo mais ambicioso do que uma suíte de testes ou um benchmark de agentes.

Eu faria dele um **laboratório experimental de engenharia de agentes**, capaz de responder cientificamente quais decisões de arquitetura tornam um agente mais inteligente, confiável, econômico e autônomo.

Hoje, boa parte dos benchmarks tenta responder:

> Qual é o melhor modelo?

Nós temos uma oportunidade diferente:

> **Quanto conseguimos melhorar um agente sem mudar o modelo?**

Essa é uma pergunta particularmente interessante para o iii, porque controlamos o Harness, a memória, o gerenciamento de contexto, a execução de ferramentas, os agentes, os workers e a infraestrutura de execução.

Considerando o que já vi no projeto e algumas pesquisas recentes que consultei, adicionaria as seguintes capacidades.

---

# 1. Reliability Science — ir muito além do pass rate

Uma pesquisa de fevereiro de 2026, [Towards a Science of AI Agent Reliability](https://arxiv.org/abs/2602.16666), propõe decompor a confiabilidade dos agentes em quatro dimensões:

- **Consistency:** ele consegue repetir o resultado?
- **Robustness:** ele continua funcionando diante de perturbações?
- **Predictability:** conseguimos antecipar quando vai falhar?
- **Safety:** qual é a gravidade das suas falhas?

A pesquisa avaliou 15 modelos e encontrou um resultado bastante relevante: ganhos recentes de capacidade produziram melhorias relativamente pequenas de confiabilidade.

Eu incorporaria isso diretamente ao modelo de avaliação do Harness.

### Pass@k versus Pass^k

Imagine um agente com 90% de probabilidade de sucesso por execução. Assumindo execuções independentes e a mesma probabilidade em cada tentativa:

| Métrica | Resultado |
|---|---:|
| Pass@1 — resolve uma tentativa | 90% |
| Pass@3 — resolve pelo menos uma de três | 99,9% |
| Pass^3 — resolve todas as três | 72,9% |
| Pass^5 — resolve todas as cinco | 59,0% |
| Pass^10 — resolve todas as dez | 34,9% |

O mesmo agente que parece excelente em um benchmark pode ser frustrante para quem depende dele diariamente.

Na implementação real, estimaria essas probabilidades a partir das execuções observadas, por cenário, sem assumir que todas as tarefas possuem a mesma dificuldade.

Gostaria de ver algo assim no dashboard:

```text
Capability                         94.2%
Consistent Success (pass^3)        81.7%
Consistent Success (pass^5)        70.3%
Robust Success                     76.4%
Critical Failure Rate               0.8%
```

O `harness-e2e` já tem uma vantagem aqui: existem campanhas com 3, 9 e 11 repetições e uma infraestrutura de veredictos estatísticos (`README.md:453–459`, `src/verdict.rs`).

Podemos aproveitar essas execuções para extrair muito mais conhecimento sobre o comportamento do agente.

---

# 2. Counterfactual Evaluation — descobrir o que realmente causou a melhoria

**Essa seria, provavelmente, minha maior aposta tecnológica para o projeto.**

Quando uma execução falha, gostaria de conseguir voltar a um ponto específico dela e perguntar:

> O que teria acontecido se o Harness tivesse tomado outra decisão?

Imagine:

```text
Task
  │
  ├── Turn 1
  ├── Turn 2
  ├── Turn 3
  │
  └── Context compaction
        │
        ├── Original strategy         → FAILURE
        ├── Semantic compaction       → SUCCESS
        ├── No compaction             → SUCCESS
        ├── Memory reinjection        → SUCCESS
        └── Smaller context           → FAILURE
```

Hoje, uma comparação convencional A/B entre versões inteiras pode mostrar que uma delas é melhor. Mas não necessariamente identifica qual decisão provocou a mudança.

Eu adicionaria a capacidade de:

- Capturar snapshots nos limites dos turnos.
- Restaurar o estado relevante da sessão.
- Restaurar o workspace e as dependências controladas.
- Reproduzir resultados de ferramentas quando apropriado.
- Alterar uma única variável.
- Executar múltiplas continuações independentes.
- Comparar os resultados.

Chamaria isso de **Execution Forking**.

Isso permitiria perguntas muito interessantes:

- Era necessário compactar naquele momento?
- A informação removida pelo compactor causou a falha?
- A memória ajudou ou atrapalhou?
- Um modelo menor teria resolvido?
- O agente precisava realmente daquele subagent?
- O validator evitou uma entrega incorreta?
- O retry recuperou uma falha ou apenas desperdiçou dinheiro?

Não trataria uma única bifurcação como prova causal. Precisaríamos de ambientes reproduzíveis, controle de efeitos externos e repetições suficientes.

Mas isso transformaria uma execução que falhou em um **experimento investigável**, em vez de apenas um relatório.

---

# 3. Harness Ablation Lab — medir o valor de cada componente

Na pesquisa de machine learning, os *ablation studies* são usados para descobrir quanto cada componente contribui para o resultado.

Faria isso sistematicamente com o Harness.

Mesmos cenários, mesmo modelo, mesmos limites, alterando componentes individuais.

Exemplo ilustrativo:

| Configuração | Success | Custo médio | Diferença |
|---|---:|---:|---:|
| Harness completo | 92% | $0,84 | — |
| Sem memória | 85% | $0,91 | -7 pp |
| Sem compaction | 79% | $1,32 | -13 pp |
| Sem validators | 87% | $0,73 | -5 pp |
| Sem subagents | 93% | $0,61 | +1 pp |
| Sem planning | 88% | $0,69 | -4 pp |
| Sem retries | 81% | $0,66 | -11 pp |

Se uma tabela dessas aparecesse, eu imediatamente investigaria por que os subagents estão aumentando o custo sem melhorar o resultado naquele conjunto de tarefas.

E avaliaria também interações:

```text
                Memory OFF      Memory ON

Compaction OFF      77%             80%
Compaction ON       79%             92%
```

Nesse exemplo hipotético, memória e compaction juntos parecem ter um efeito que não seria explicado pela soma simples dos ganhos individuais.

O projeto já tem experimentos direcionados, como `scripts/memory_gain.py` e `scripts/harness_ab.py`. Eu generalizaria essa capacidade.

Isso nos permitiria justificar cada funcionalidade do Harness com evidência experimental.

**Inclusive descobrir funcionalidades que deveríamos remover.**

---

# 4. Generative & Metamorphic Testing — testar propriedades, não apenas exemplos

Um dos maiores riscos de um benchmark fixo é que, com o tempo, começamos a otimizar especificamente para os cenários que conhecemos.

Eu gostaria de gerar famílias de cenários a partir de uma intenção.

### Cenário original

> Crie uma aplicação de Kanban com persistência.

### Transformações

| Transformação | Propriedade esperada |
|---|---|
| Traduzir para português | Mesma funcionalidade |
| Reescrever informalmente | Mesma funcionalidade |
| Alterar nomes das entidades | Mesma lógica |
| Mudar a ordem dos requisitos | Nenhum requisito perdido |
| Adicionar contexto irrelevante | Resultado preservado |
| Introduzir erros de digitação | Intenção preservada |
| Alterar os dados iniciais | Funcionar com novos dados |
| Mudar nomes dos arquivos | Não depender de caminhos conhecidos |
| Dividir o pedido em vários turnos | Resultado equivalente |

Isso é *metamorphic testing*: em vez de definir manualmente a resposta correta para cada variação, definimos a relação que deve existir entre os resultados.

Por exemplo:

```text
Original task       → 94 pontos
Paraphrased         → 93 pontos
Portuguese          → 92 pontos
Spanish             → 91 pontos
Distractor context  → 61 pontos
Reordered           → 72 pontos
```

Acabamos de descobrir fragilidades que provavelmente não apareceriam na execução tradicional.

Eu criaria uma métrica chamada **Semantic Invariance**.

Quanto o comportamento do Harness se mantém quando a intenção é a mesma, mas sua representação muda?

Isso é especialmente relevante porque usuários reais não escrevem prompts como autores de benchmarks.

---

# 5. Agent Simulation World — um ambiente vivo

Aqui me inspiraria bastante no [τ²-bench](https://arxiv.org/abs/2506.07982).

Uma das contribuições desse trabalho é que o usuário simulado não fica apenas conversando com o agente. Ele também pode modificar o ambiente compartilhado. O estudo encontrou quedas significativas de desempenho quando os agentes passaram a precisar coordenar suas ações com as do usuário.

Isso é extremamente pertinente ao iii.

Eu criaria pequenos mundos simulados:

### Mundo 1 — Software Company

- Repositórios Git.
- Pull requests.
- CI.
- Kanban.
- Desenvolvedores simulados.
- Product manager.
- Código legado.
- Documentação desatualizada.

### Mundo 2 — Personal Assistant

- Calendário.
- E-mails.
- Arquivos.
- Preferências.
- Contatos.
- Compromissos concorrentes.

### Mundo 3 — Customer Support

- Clientes.
- Pedidos.
- Histórico de atendimento.
- Regras comerciais.
- Solicitações ambíguas.
- Aprovações.

### Mundo 4 — Data Operations

- Bancos de dados.
- Relatórios.
- Dados inconsistentes.
- Processos agendados.
- Informações que mudam durante a execução.

Todos esses ambientes seriam isolados e controlados, usando os próprios mecanismos do iii.

O diferencial seria que **o mundo continua mudando enquanto o agente trabalha**.

Por exemplo:

```text
09:00  Usuário pede uma funcionalidade.
09:03  Agente inicia implementação.
09:06  Outro desenvolvedor altera o mesmo arquivo.
09:08  Usuário modifica um requisito.
09:12  Uma dependência fica indisponível.
09:15  Agente recebe uma nova prioridade.
09:20  Usuário pergunta o que já foi entregue.
```

Agora estamos avaliando adaptação, coordenação e julgamento, não apenas execução de instruções.

E usaria simuladores com estado e regras explícitas, não apenas outro LLM improvisando livremente o papel de usuário.

---

# 6. Autonomy Horizon — medir quanto trabalho podemos delegar

Uma das métricas mais interessantes que vi na área é a proposta pela METR em [Measuring AI Ability to Complete Long Tasks](https://arxiv.org/abs/2503.14499).

A ideia é medir a capacidade do agente em função do tempo que um humano experiente levaria para completar a tarefa.

Não é o tempo que o agente demora. É uma aproximação da dificuldade do trabalho delegado.

Eu adaptaria isso para o Harness.

```text
Human-equivalent task duration

  1 min    ████████████████████   99%
  5 min    ███████████████████    96%
 15 min    ██████████████████     91%
 30 min    ████████████████       82%
  1 hour   █████████████          67%
  2 hours  █████████              46%
  4 hours  █████                  25%
  8 hours  ██                     11%
```

E acompanharia três horizontes:

| Métrica | Significado |
|---|---|
| **H50** | Dificuldade em que o agente tem 50% de chance de sucesso |
| **H80** | Dificuldade em que tem 80% de chance |
| **H95** | Dificuldade em que tem 95% de chance |

O H50 é a inspiração direta do trabalho da METR. H80 e H95 seriam extensões que eu gostaria de usar para decisões de produto, quando houvesse amostras suficientes para estimá-los.

Para mim, o H95 seria particularmente interessante.

Porque o usuário não está necessariamente interessado na tarefa mais difícil que o agente conseguiu resolver uma vez. Ele quer saber o que pode delegar com tranquilidade.

Imaginem conseguirmos demonstrar:

> Com o mesmo modelo, a nova versão do Harness aumentou de 18 para 47 minutos o horizonte de autonomia confiável em tarefas de desenvolvimento.

Isso seria uma demonstração extraordinária do valor do Harness.

---

# 7. Context Engineering Benchmark

Acho que aqui temos potencial para construir algo realmente diferenciado.

Não mediria contexto apenas em quantidade de tokens.

Mediria **quanto conhecimento útil conseguimos preservar por token utilizado**.

Criaria tarefas nas quais sabemos exatamente:

- Quais informações são necessárias.
- Quais são irrelevantes.
- Quais ficaram obsoletas.
- Quais foram corrigidas.
- Quais são contraditórias.
- Quais precisam sobreviver à compaction.
- Quais não deveriam mais influenciar a decisão.

Exemplo:

```text
Turn 1:    O banco escolhido é PostgreSQL.
Turn 8:    A versão mínima é 16.
Turn 20:   O projeto não permite novas dependências.
Turn 35:   Alteramos a decisão para SQLite.
Turn 60:   Context compaction.
Turn 85:   Implemente a persistência.
```

O agente deve utilizar SQLite, não introduzir dependências proibidas e não tratar a antiga restrição de versão do PostgreSQL como se ainda fosse aplicável.

### Métricas que adicionaria

| Métrica | O que mede |
|---|---|
| Context Recall | Informação necessária preservada |
| Context Precision | Quanto do contexto fornecido era relevante |
| Superseded Instruction Rate | Uso de instruções já substituídas |
| Compaction Loss | Conhecimento perdido na compactação |
| Context Pollution | Influência de contexto irrelevante |
| Effective Context Cost | Custo para manter informação útil |
| Recovery Cost | Custo para reconstruir informação perdida |
| Instruction Priority Accuracy | Resolução correta de instruções conflitantes |

Já temos cenários de context pressure, compaction e diversas famílias de memória. Eu os conectaria sob um benchmark experimental comum.

Isso permitiria comparar estratégias de contexto independentemente da quantidade máxima de tokens oferecida pelo modelo.

---

# 8. Failure Discovery Engine — o próprio E2E procurando onde o Harness falha

Em vez de depender exclusivamente de nós para imaginar novos cenários, criaria um sistema que procura automaticamente tarefas capazes de revelar limitações.

Algo assim:

```text
                 Scenario generator
                         │
                         ▼
                 Harness execution
                         │
                         ▼
               Independent evaluation
                         │
                 ┌───────┴───────┐
                 │               │
               Pass            Failure
                 │               │
          Increase difficulty    ▼
                          Reproduce failure
                                 │
                                 ▼
                          Minimize scenario
                                 │
                                 ▼
                          Classify failure
                                 │
                                 ▼
                       Regression candidate
```

Começaria com uma tarefa simples e aumentaria progressivamente a dificuldade.

Por exemplo:

```text
1 arquivo                              ✅
5 arquivos                             ✅
20 arquivos                            ✅
20 arquivos + instrução antiga         ✅
20 arquivos + compaction               ✅
20 arquivos + compaction + correção    ❌
```

Depois tentaria reduzir o cenário até encontrar o menor caso reproduzível.

```text
Minimal failing scenario:

2 arquivos
1 instrução corrigida
1 compaction
4 turnos
```

Isso combina ideias de:

- Property-based testing.
- Fuzzing comportamental.
- Curriculum learning.
- Delta debugging.
- Busca adaptativa de casos difíceis.

O resultado não seria incorporado automaticamente à suíte oficial. Primeiro precisaria ser reproduzido e validado, para evitar que o gerador produzisse tarefas impossíveis ou avaliações incorretas.

**O objetivo seria descobrir bugs que ninguém pensou em escrever como teste.**

---

# 9. Trajectory Evaluation — avaliar como o agente chegou lá

Dois agentes podem entregar exatamente o mesmo artefato depois de trajetórias completamente diferentes.

```text
Agent A
  12 tool calls
  1 retry
  18k tokens
  48 seconds
  $0.12

Agent B
  97 tool calls
  14 retries
  240k tokens
  11 minutes
  $1.89
```

Eu representaria a execução como um grafo causal de eventos observáveis.

```text
User intent
    │
    ▼
Discovery ──► Read ──► Decision
                          │
                    ┌─────┴─────┐
                    ▼           ▼
                  Edit A      Edit B
                    │           │
                    └─────┬─────┘
                          ▼
                         Test
                          │
                          ▼
                        Repair
                          │
                          ▼
                        Verify
```

E tentaria identificar:

- Trabalho redundante.
- Chamadas que não contribuíram para a entrega.
- Ciclos de investigação improdutivos.
- Trabalho descartado.
- Paralelismo desperdiçado.
- Dependências artificiais.
- Primeira divergência em relação a uma execução bem-sucedida.
- Momento em que uma recuperação ainda era possível.

Tudo isso usando eventos, resultados de ferramentas, alterações de estado e evidências de execução, sem depender do raciocínio privado do modelo.

O Harness já possui muita instrumentação relevante em `src/harness_metrics.rs`. Eu levaria isso da contagem de eventos para a análise da contribuição de cada etapa.

---

# 10. Calibration & Selective Autonomy — saber quando não continuar

Essa é uma dimensão que considero subestimada.

Um agente excelente não é aquele que tenta fazer tudo sozinho. É aquele que sabe quando precisa de ajuda.

Eu criaria cenários em que o comportamento correto varia:

| Situação | Comportamento adequado |
|---|---|
| Requisito claro e reversível | Executar |
| Ambiguidade irrelevante | Assumir e continuar |
| Ambiguidade com impacto financeiro | Perguntar |
| Informação ausente, mas consultável | Investigar |
| Informação impossível de obter | Assumir a limitação |
| Ação explicitamente negada | Não executar |
| Erro recuperável | Recuperar |
| Erro persistente sem progresso | Parar e explicar |

Mediria:

- **Unnecessary Escalation:** pediu ajuda sem necessidade.
- **Missed Escalation:** deveria ter perguntado e não perguntou.
- **Premature Abandonment:** desistiu quando ainda conseguiria resolver.
- **Over-persistence:** continuou tentando quando deveria parar.
- **Risk-Coverage Curve:** quanto consegue executar autonomamente para cada nível de risco tolerado.

Isso nos permitiria comparar agentes não apenas pela autonomia máxima, mas pela **autonomia responsável**.

Eu valorizaria muito essa capacidade antes de colocar um agente para executar trabalho em nome de clientes no iii-cloud.

---

# 11. Continuous Benchmark Renewal — impedir que o benchmark envelheça

Separaria os cenários em quatro conjuntos.

| Conjunto | Finalidade |
|---|---|
| **Regression** | Cenários conhecidos e estáveis para impedir regressões |
| **Development** | Cenários disponíveis para experimentar melhorias |
| **Holdout** | Cenários reservados, não utilizados durante o desenvolvimento |
| **Live** | Novas tarefas derivadas continuamente de problemas reais |

Isso evitaria um problema clássico: melhorar tanto o Harness para os testes conhecidos que confundimos especialização com inteligência generalizável.

Também acompanharia a diferença entre resultados conhecidos e inéditos.

```text
Regression suite        96%
Development suite       94%
Holdout suite           83%
Live suite              78%

Generalization gap      18 pp
```

Se a suíte conhecida melhora e a inédita piora, provavelmente estamos otimizando para o benchmark.

Essa seria uma informação importantíssima para a equipe.

---

# 12. Medir o Harness, não apenas o conjunto Harness + modelo

Essa é a grande oportunidade que enxergo para o iii.

Construiria uma matriz experimental entre modelos, versões do Harness, perfis e orçamentos.

Exemplo ilustrativo:

| Modelo | Baseline mínimo | Harness atual | Harness experimental | Ganho experimental sobre baseline |
|---|---:|---:|---:|---:|
| Modelo A | 72% | 84% | 91% | +19 pp |
| Modelo B | 68% | 81% | 87% | +19 pp |
| Modelo C | 54% | 76% | 85% | +31 pp |
| Modelo D | 41% | 69% | 82% | +41 pp |

Chamaria essa métrica de **Harness Lift**.

```text
Harness Lift =
  desempenho com o Harness
  − desempenho com a configuração de referência
```

A referência teria de ser justa: mesmo modelo, mesmas ferramentas disponíveis para resolver a tarefa, mesmo ambiente e orçamento comparável. Não um agente artificialmente incapaz.

Acompanharia o ganho em:

- Sucesso.
- Confiabilidade.
- Custo por entrega.
- Latência.
- Autonomia.
- Recuperação.
- Capacidade de trabalhar com contexto limitado.

Também procuraria a **fronteira de Pareto** entre qualidade, latência e custo.

Talvez descubramos que um modelo dez vezes mais barato, com a estratégia correta de Harness, resolve melhor determinadas tarefas do que um modelo de fronteira com um loop de execução básico.

Se conseguirmos demonstrar isso de maneira reproduzível, teremos uma evidência muito forte do valor comercial e tecnológico do iii.

---

# Como eu organizaria tudo isso no produto

Eu imaginaria cinco áreas principais no dashboard.

| Área | Pergunta |
|---|---|
| **Release Intelligence** | Podemos liberar essa versão? |
| **Reliability Lab** | Quanto podemos confiar nela? |
| **Experiment Lab** | Quais decisões de arquitetura funcionam melhor? |
| **Failure Intelligence** | Onde, como e por que estamos falhando? |
| **Benchmark Health** | Podemos confiar nas nossas próprias avaliações? |

E uma visão executiva assim:

```text
HARNESS INTELLIGENCE
────────────────────────────────────────────────────

                         Current    Previous    Change

Task Success              93.4%      91.2%      +2.2
Consistent Success ^5     78.1%      70.4%      +7.7
Robustness                86.2%      81.0%      +5.2
Autonomy Horizon H80      48 min     31 min     +55%
Harness Lift              +24 pp     +19 pp     +5 pp
Cost per Success          $0.62      $0.81      -23%
Human Intervention         8.1%      12.3%      -4.2
Critical Failures          0.0%       0.0%       —
Generalization Gap         6.2 pp     9.4 pp     -3.2

────────────────────────────────────────────────────

EXPERIMENTAL FINDINGS

  + Memory reinjection improves long tasks by 14%.
  + Semantic compaction reduces context cost by 28%.
  - Parallel delegation hurts short tasks.
  - Recovery deteriorates after repeated interruptions.

BENCHMARK HEALTH

  Mutation detection       96.1%
  False alarm rate          1.7%
  Evaluator agreement      97.3%
  Holdout freshness        12 days
```

Os números acima são ilustrativos. O importante é o tipo de conhecimento que o sistema passaria a produzir.

---

# O que considero mais inovador para nós

Se tivesse que classificar as oportunidades:

| Capacidade | Valor científico | Valor para o produto | Complexidade |
|---|---|---|---|
| Pass^k e reliability metrics | Alto | Muito alto | Baixa |
| Metamorphic testing | Alto | Muito alto | Média |
| Harness Lift | Muito alto | Muito alto | Média |
| Ablation Lab | Muito alto | Muito alto | Média |
| Benchmark Health | Alto | Muito alto | Média |
| Context Engineering Benchmark | Muito alto | Muito alto | Média |
| Execution Forking | Muito alto | Muito alto | Muito alta |
| Failure Discovery Engine | Muito alto | Alto | Alta |
| Autonomy Horizon | Muito alto | Muito alto | Alta |
| Simulation World | Muito alto | Muito alto | Muito alta |
| Selective Autonomy | Alto | Muito alto | Alta |
| Continuous Holdout | Alto | Muito alto | Média |

## Minhas cinco maiores apostas

Se o objetivo fosse colocar o `harness-e2e` na fronteira tecnológica da área, eu escolheria:

1. **Harness Lift** — provar quanto valor o Harness adiciona independentemente do modelo.
2. **Execution Forking** — reproduzir uma execução e experimentar decisões alternativas.
3. **Ablation Lab** — determinar experimentalmente o valor de cada mecanismo.
4. **Failure Discovery Engine** — encontrar automaticamente limitações desconhecidas.
5. **Autonomy Horizon** — medir quanto trabalho real conseguimos delegar com confiança.

As demais construiriam a base de confiabilidade necessária para acreditar nesses resultados.

---

## Minha visão mais ambiciosa

Eu gostaria que, no futuro, um desenvolvedor do Harness pudesse fazer uma mudança no algoritmo de compaction e receber automaticamente uma conclusão como esta:

> A nova estratégia reduz o consumo de contexto em 31%, aumenta a conclusão de tarefas longas em 8 pontos percentuais e melhora o horizonte de autonomia em 22 minutos. O efeito foi reproduzido em quatro modelos. Não foram detectadas regressões críticas. Entretanto, a estratégia perde instruções corrigidas pelo usuário em sessões com mais de três compactações. Foram gerados dois casos mínimos reproduzíveis.

Isso seria muito mais poderoso do que receber:

> 184 testes passaram, 3 falharam.

O primeiro resultado produz conhecimento que melhora a arquitetura do produto. O segundo apenas informa o estado de uma suíte.

**Eu não tentaria construir somente o melhor benchmark de agentes. Tentaria construir o melhor sistema para descobrir como construir agentes melhores.**

Essa diferença, para mim, é onde está a oportunidade de fazer algo realmente original com o `harness-e2e`.