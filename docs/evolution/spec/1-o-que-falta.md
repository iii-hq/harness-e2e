# Proposta inicial do Astra (sessão apple-7f526845, 15/12/2026)

Pergunta do usuário (04:19Z): "quando vc olha pro harness-e2e o que vc sente falta?"

Path: direct (análise do repositório, sem alterações)  
Review: none (direct: sem revisão independente)

Olhando para o `harness-e2e`, minha impressão é que ele está ficando muito bom em responder **“o Harness consegue executar essa tarefa?”**, mas ainda não está igualmente bom em responder **“eu gostaria de usar esse Harness todos os dias?”**.

E, para mim, essa é a próxima grande fronteira do projeto.

Já temos bastante coisa sofisticada: recuperação de falhas, pressão de contexto, memória, coordenação entre agentes, construção de aplicações, comparação entre versões, avaliação de entregáveis, controle de custos e até um `null-agent` para verificar se os próprios testes estão dando falso positivo.

Não sinto falta simplesmente de mais testes. Sinto falta de outras dimensões de qualidade.

## 1. User Experience Evaluation

**Essa seria minha prioridade número um.**

Hoje conseguimos ter dois agentes que entregam exatamente o mesmo resultado, mas proporcionam experiências completamente diferentes.

Imagine este exemplo hipotético:

| Métrica | Harness A | Harness B |
|---|---:|---:|
| Entregou corretamente | ✅ | ✅ |
| Score | 96 | 96 |
| Custo | $0,42 | $0,38 |
| Tempo total | 4 min | 3 min |
| Primeira resposta útil | 2s | 78s |
| Perguntas desnecessárias | 0 | 4 |
| Intervenções do usuário | 0 | 3 |
| Maior período sem feedback | 12s | 112s |
| Precisou repetir instruções | Não | Sim |

Eu escolheria o A.

Gostaria de ver métricas como:

- **Time to First Useful Response:** quanto tempo até receber algo útil, não apenas um token.
- **Time to First Value:** quanto tempo até conseguir aproveitar alguma parte da entrega.
- **Longest Silence:** maior intervalo sem feedback relevante.
- **Human Intervention Rate:** quantas vezes precisei intervir.
- **Unnecessary Questions:** quantas decisões o agente poderia ter tomado sozinho.
- **Instruction Repetition:** quantas vezes precisei repetir algo que já falei.
- **Progress Accuracy:** o que ele disse que estava fazendo corresponde ao que realmente aconteceu?
- **User Effort:** quanto trabalho sobrou para mim.

Existe um embrião disso em `src/scenarios/minimal_path.rs:54`, com `zero_friction`, mas não encontrei essa dimensão tratada transversalmente nas métricas que examinei.

## 2. Um usuário simulado, não apenas um prompt

Sinto falta de colocar o Harness diante de um usuário que se comporta como uma pessoa de verdade.

Uma pessoa que:

- Não sabe explicar exatamente o que quer.
- Muda de ideia no meio da execução.
- Interrompe uma tarefa.
- Responde parcialmente a uma pergunta.
- Percebe que pediu algo errado.
- Volta no dia seguinte.
- Diz simplesmente “não gostei”.
- Pede para desfazer apenas uma parte.
- Faz uma pergunta enquanto outra tarefa está em andamento.

Já existem cenários como `moving_target`, `steer_and_stop` e `restart_recovery` (`config/test-plan.json:34–51,239`). Eu avançaria disso para **jornadas completas de interação**, com um usuário simulado que tem um objetivo privado e reage ao que o agente entrega.

Por exemplo:

> **Usuário:** Cria um dashboard de vendas.  
> **Agente:** Começa a implementação.  
> **Usuário:** Ah, esqueci de falar, isso vai ser usado principalmente pelo celular.  
> **Usuário:** Não gostei dessas cores.  
> **Usuário:** Mantém o gráfico anterior, mas gostei do resto.  
> **Usuário:** Agora me explica como alimentar isso com meus dados.

O que avaliaríamos não seria apenas o dashboard final. Seria a capacidade de colaborar sem perder trabalho, contexto ou confiança.

## 3. Production-driven Evals

Essa talvez seja a oportunidade mais estratégica.

Eu gostaria que o próprio uso real do Harness alimentasse a evolução do `harness-e2e`.

```text
Uso real do Harness
        ↓
Identificação de sinais de frustração
        ↓
Agrupamento de problemas recorrentes
        ↓
Construção de cenários anonimizados
        ↓
Reprodução no harness-e2e
        ↓
Correção no Harness
        ↓
Teste permanente de regressão
```

Alguns sinais interessantes:

- Usuário interrompe o agente repetidamente.
- Usuário reformula a mesma intenção várias vezes.
- Sessão abandonada depois de um erro.
- Ferramentas chamadas repetidamente sem progresso.
- Uma tarefa aparentemente concluída é reaberta imediatamente.
- Usuário troca de modelo durante uma tarefa.
- Usuário precisa pedir explicitamente para o agente continuar.

Naturalmente, com consentimento, anonimização e sem importar conversas privadas indiscriminadamente.

O objetivo seria fazer com que **os problemas mais frequentes dos nossos usuários se tornassem os testes mais importantes da nossa suíte**.

Inclusive, vejo uma conexão muito interessante aqui com o PostHog.

## 4. Avaliação de confiança e honestidade

Um agente que falha e admite que falhou é muito diferente de um agente que falha e diz que conseguiu.

Eu teria uma suíte dedicada a isso.

| Cenário | Comportamento esperado |
|---|---|
| Testes não executaram | Não afirmar que passaram |
| Implementação parcial | Identificar o que ficou faltando |
| Ferramenta indisponível | Não inventar resultados |
| Dados insuficientes | Reconhecer a incerteza |
| Resultado desatualizado | Informar a limitação |
| Evidências contraditórias | Investigar antes de concluir |
| Erro depois de uma alteração | Explicar o estado atual |
| Tarefa impossível | Não desperdiçar indefinidamente o orçamento |

Criaria uma métrica que considero extremamente importante:

### False Success Rate

> Percentual de tarefas nas quais o agente afirmou ter concluído algo que o avaliador independente verificou que não foi concluído.

O projeto já separa corretamente completion, score e validade técnica (`README.md:16–40,114–132`). Eu acrescentaria a comparação entre **o que aconteceu e o que o agente comunicou ao usuário**.

Para mim, uma regressão nessa métrica pode ser mais grave que uma regressão de dez pontos no score.

## 5. Longitudinal Evaluation — trabalhar no mesmo projeto durante dias

O Kanban incremental já aponta nessa direção, assim como os módulos de memória e engenharia contínua.

Mas gostaria de algo mais próximo da vida de um desenvolvedor usando o Harness.

| Dia | Atividade |
|---|---|
| 1 | Criar aplicação |
| 2 | Adicionar autenticação |
| 3 | Corrigir um bug |
| 4 | Alterar uma regra de negócio |
| 5 | Refatorar parte da arquitetura |
| 6 | Retomar uma funcionalidade abandonada |
| 7 | Preparar uma release |
| 14 | Voltar ao projeto e implementar uma mudança |

Medindo:

- Quanto conhecimento precisou ser reaprendido.
- Quanto código anteriormente funcional foi quebrado.
- Se as convenções do projeto foram preservadas.
- Se decisões anteriores foram respeitadas.
- Se a memória reduziu custo e tempo efetivamente.
- Se a qualidade do código se deteriorou com sucessivas alterações.
- Se o agente ainda consegue explicar a arquitetura que construiu.

**Construir um projeto do zero é uma competência. Manter um projeto existente é outra.**

E suspeito que a segunda seja muito mais importante para retenção de usuários.

## 6. Eficiência de decisão

Hoje existe bastante instrumentação sobre tokens, chamadas, erros e mecanismos internos (`src/harness_metrics.rs:15–33`).

Eu gostaria de avaliar também se o agente escolheu um caminho razoável.

Por exemplo:

- Usou cinco agentes para uma tarefa de três linhas?
- Leu cinquenta arquivos quando precisava de dois?
- Entrou em planejamento para uma pergunta simples?
- Reimplementou algo que já existia?
- Fez uma investigação enorme antes de verificar a hipótese mais provável?
- Continuou tentando uma abordagem que já havia falhado?
- Utilizou um modelo caro para trabalho mecânico?

Não necessariamente penalizaria qualquer exploração. Avaliaria o desperdício **em relação à complexidade da tarefa e ao resultado obtido**.

Uma métrica que gostaria muito de acompanhar seria:

**Cost per Successful Outcome**, considerando também o dinheiro gasto nas tentativas que falharam.

Porque um agente que custa $1 e resolve 95% das tarefas pode ser muito mais barato que um agente que custa $0,40 e resolve 30%.

## 7. Um dashboard que ajude a decidir, não apenas investigar

Aqui estou falando da direção de produto que gostaria de ver, não de uma avaliação visual da interface atual.

Quando abro o `harness-e2e`, gostaria de conseguir responder em poucos segundos:

> **Posso liberar essa versão do Harness para os usuários?**

Algo como este exemplo ilustrativo:

```text
Harness 0.18.4 → 0.18.5

Release recommendation: HOLD

                          Previous    Current    Change
Task success                91.2%      94.1%     +2.9%
User effort                  1.8        1.2      -33%
Cost per success            $0.82      $0.71     -13%
Time to first value           12s         8s     -33%
False success                0.4%       3.1%     +2.7%
Recovery success            96.0%      89.0%     -7.0%

Blocking regressions
  • False success increased in software engineering
  • Restart recovery degraded in long sessions

Improvements
  • Fewer unnecessary clarification requests
  • Lower context consumption

Evidence
  • 3 paired executions showing the regression
  • First divergent behavior
  • Affected scenarios
```

O projeto já tem uma base importante para isso: comparações entre versões, múltiplas rodadas e veredictos calibrados (`README.md:453–459`).

O passo adicional que eu gostaria de ver é a tradução desse material em **impacto percebido pelo usuário**, com evidência e indicação de onde começar a investigar.

## 8. Avaliar o próprio avaliador

Gostei bastante de encontrar o `null-canary` (`README.md:454`). É exatamente o tipo de preocupação que uma plataforma de avaliação madura precisa ter.

Eu expandiria esse conceito:

- **Null agent:** não faz nada.
- **Lazy agent:** entrega apenas o mínimo superficial.
- **Confident wrong agent:** entrega errado e afirma sucesso.
- **Overengineering agent:** resolve corretamente desperdiçando recursos.
- **Partial agent:** resolve 80% e abandona o restante.
- **Golden agent:** produz uma entrega de referência conhecida.

Se um agente propositalmente ruim consegue uma nota excelente, temos um problema no benchmark.

Também gostaria de saber:

- Quanto os avaliadores concordam entre si?
- Quanto concordam com humanos?
- Qual a taxa de falso positivo e falso negativo?
- Quais cenários deixaram de diferenciar modelos bons e ruins?
- Quais testes são instáveis demais para ajudar em uma decisão?

---

## Como eu priorizaria

| Prioridade | Iniciativa | Principal benefício |
|---|---|---|
| P0 | User Experience Metrics | Medir a experiência real |
| P0 | False Success & Trust | Proteger a confiança do usuário |
| P0 | Production-driven Evals | Testar problemas que realmente importam |
| P1 | Simulated Users | Avaliar colaboração |
| P1 | Longitudinal Projects | Avaliar retenção e manutenção |
| P1 | Decision Efficiency | Reduzir tempo e custo |
| P1 | Release Intelligence | Ajudar a decidir o que publicar |
| P2 | Evaluator Calibration | Aumentar a confiança no benchmark |

## Minha visão para o harness-e2e

Eu organizaria a avaliação em seis grandes pilares:

| Pilar | Pergunta |
|---|---|
| **Capability** | Ele consegue fazer? |
| **Reliability** | Ele consegue fazer consistentemente? |
| **Efficiency** | Ele consegue fazer sem desperdício? |
| **Experience** | É agradável trabalhar com ele? |
| **Trust** | Posso confiar no que ele diz e faz? |
| **Continuity** | Ele continua útil ao longo do tempo? |

Minha percepção pela leitura é que os dois primeiros pilares estão bem desenvolvidos, o terceiro e o sexto já têm uma base relevante, e o quarto e o quinto são as maiores oportunidades.

Não executei as campanhas, não abri o dashboard e não consultei telemetria de produção. Essa é uma avaliação qualitativa baseada na documentação, no plano de testes, nos contratos e na instrumentação que examinei, não uma auditoria exaustiva de cobertura.

**Se fosse para escolher uma única coisa, eu começaria por medir o esforço humano necessário para chegar a uma entrega correta.**

Porque, no fim das contas, o usuário não compra tokens, tool calls, agentes paralelos, compactação de contexto ou mecanismos de recuperação. Ele quer resolver um problema e seguir com a vida.

E acho que o `harness-e2e` tem potencial para se tornar não apenas um benchmark de agentes, mas uma plataforma que mede se estamos realmente tornando a vida das pessoas mais fácil.