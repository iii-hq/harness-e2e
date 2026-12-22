# Evolução do harness-e2e

Este PR leva o harness-e2e ao que pedem as três respostas de 15/12/2026, em `spec/`:

- [`1-o-que-falta.md`](spec/1-o-que-falta.md): experiência do usuário, sucesso falso, evals vindos do uso real, usuário simulado, projetos longitudinais, eficiência de decisão, inteligência de release e avaliação do avaliador.
- [`2-confianca.md`](spec/2-confianca.md): regressões históricas, mutações, reprodutibilidade (A/A), avaliador que não se deixa enganar, atribuição de falha, garantias que a média não esconde, verde que representa o uso real e a página Benchmark Health.
- [`3-estado-da-arte.md`](spec/3-estado-da-arte.md): ciência da confiabilidade (pass^k), forking de execução, ablações, testes metamórficos, mundos simulados, horizonte de autonomia, benchmark de engenharia de contexto, descoberta de falhas, avaliação de trajetória, autonomia seletiva, renovação contínua e Harness Lift.

As três respostas são a especificação. Tudo o que elas descrevem é implementado aqui, na ordem de prioridade que elas mesmas dão, e as decisões saem do texto delas.

## Como o trabalho acontece

- **Um PR só.** Todo o trabalho entra nesta branch (`feat/e2e-evolution`), em commits pequenos, enviados com frequência.
- **Acompanhamento.** A descrição do PR tem a lista de tudo o que as respostas pedem. Cada item terminado é marcado nela e ganha um comentário no PR com o resultado: o que mudou, onde está e o número ou a tela que produziu.
- **Pausa.** Com o label `pausado` no PR, o agente termina o passo atual, envia o que tiver, comenta onde parou e espera o label sair.
- **Nada se perde.** O ambiente de desenvolvimento é uma EC2. Desligá-la não perde nada, porque o trabalho já está enviado.
- **Fim.** Com tudo implementado e a CI verde, o PR sai de rascunho e ganha um comentário final com cada item, onde está e o que mediu. Depois a EC2 é desligada, sem ser destruída.

## Insumos

- **Release Control:**
  - `GET https://release.iii.dev/api/executions` lista as séries por suíte;
  - `GET https://release.iii.dev/api/test-executions/<id>` traz `runs[]`, um por cenário × repetição, com `score`, `completion`, `failureCode`, `technical`, `harnessVersion`, `criteria`, tokens e `wallTimeMs`;
  - autenticação com `Authorization: Bearer $RC_API_KEY`;
  - `regression` roda todo dia (21 cenários × 11 repetições), `onboarding` também, e `software-engineering` a cada 2 dias.
- **Kit `~/tmp/recomeco-e2e-2026-12-17/`**, na máquina do usuário e copiado para a EC2:
  - `dados/`: campanha real de 17/12 com Claude Opus 5.5 e Codex GPT-6.3 Astra por assinatura (198 execuções, A/A e A/B por modelo, 19 travamentos do provedor registrados no gateway);
  - `arquivo/cadeia-97c83e.bundle`: código de uma tentativa anterior, livre para reaproveitar. A branch `workflow/e2e-evolution-97c83e-g2` tem versões de pilot, experience, benchmark health, research e telas, e a `worktree-kan-741-real-campaign` tem `scripts/real_campaign/`, que roda modelos por assinatura numa EC2 sem levar o login para lá.

## Bugs já conhecidos no main, para corrigir aqui

- Um travamento do provedor (stream quebrado ou upstream inacessível depois do timeout) é contado como erro do modelo. Na campanha de 17/12, as 4 notas baixas caíram em invocações com travamento.
- Os sinks têm id fixo (`src/observe.rs:15`, `src/turn_lifecycle.rs:16`), então dois runners no mesmo engine e namespace roubam os eventos um do outro.
- A versão que o harness informa sobre si fica um release atrás.
- `scripts/terminal_bench/iii_harbor_agent.py:564` usa `asyncio.Server.close_clients()`, que só existe a partir do Python 3.13, e a imagem usa o 3.12.
