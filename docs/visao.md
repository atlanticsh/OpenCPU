# Visão do OpenCPU

> Status: rascunho de direção do projeto (dezembro de 2026). Decisões marcadas
> como **em aberto** ainda não foram tomadas.

## Em uma frase

**OpenCPU é uma infraestrutura aberta, em Rust, para traduzir código de máquina
de uma CPU para outra, com WebAssembly como alvo de primeira classe.**

**O nome OpenCPU se refere só ao núcleo.** Os produtos construídos sobre ele têm
nomes e marcas próprios. O primeiro (nome provisório **Wemux**) é um runtime
para rodar as principais linguagens de programação inteiramente no dispositivo
do usuário, dentro do navegador, em dois modelos: um leve, sem kernel
(concorrente direto do WebContainers), e um completo, com Linux inteiro.

## O problema

Playgrounds, plataformas de ensino e ferramentas de geração de apps (Replit,
Lovable, CodeSandbox…) rodam o código do usuário em **servidores**: cada sessão
é um container ou uma VM na nuvem. Isso tem custos que crescem com o número de
usuários (computação, isolamento, ociosidade) e acrescenta latência e
dependência de rede.

Boa parte desse trabalho poderia rodar **no próprio dispositivo do usuário**, que
hoje tem CPU de sobra. O que falta é um jeito de executar software Linux
**sem modificação** dentro do navegador, com velocidade aceitável e isolamento
garantido pelo sandbox do próprio navegador.

## As camadas

```
┌──────────────── Produtos (marcas próprias, fora do OpenCPU) ──────┐
│  Wemux (provisório): imagens congeladas por linguagem + SDK JS     │
└───────────────┬──────────────────────────────────┬───────────────┘
                │                                  │
┌──── Modo usuário (opencpu-user) ────┐ ┌── Modo sistema (opencpu-system) ──┐
│ loader ELF · camada de syscalls ·   │ │ CPU privilegiada · soft-MMU ·     │
│ FS virtual · snapshot de processo   │ │ dispositivos · snapshot da máquina│
└───────────────┬─────────────────────┘ └─────────────────┬─────────────────┘
                └──────────────────┬──────────────────────┘
┌──────────────────────── Runtime (opencpu-runtime) ───────────────┐
│  dispatcher · cache de blocos · interface de memória guest        │
└───────────────────────────────┬──────────────────────────────────┘
                                │
┌──────────────────────── Núcleo de tradução ──────────────────────┐
│  decoders ─► lifters ─► IR ─► otimizações ─► backends             │
│  (por ISA)   (por ISA)  (comum)              Wasm · Cranelift ·   │
│                                              interpretador         │
└──────────────────────────────────────────────────────────────────┘
```

O **OpenCPU não é só o decoder**: é todo o núcleo de tradução e o runtime
genérico. O decoder é a primeira peça, mas a peça mais valiosa é a **IR**, porque
é ela que permite somar ISAs e hosts sem multiplicar o trabalho (N frontends +
M backends em vez de N×M tradutores).

### Crates (crates.io) — proposta

| Crate | Conteúdo |
|---|---|
| `opencpu` | Fachada que reexporta o resto; ponto de entrada da documentação |
| `opencpu-ir` | Tipos, operações e terminadores da IR; especificação estável |
| `opencpu-decode-riscv`, `-aarch64`, `-x86` | Bytes → instrução estruturada + disassembler |
| `opencpu-lift-riscv`, `-aarch64`, `-x86` | Instrução → IR |
| `opencpu-opt` | Passadas na IR (flags mortas, constantes, registradores redundantes) |
| `opencpu-interp` | Interpretador da IR: referência de corretude e fallback |
| `opencpu-backend-wasm` | IR → módulos WebAssembly (alvo principal) |
| `opencpu-backend-cranelift` | IR → código nativo (hosts x86-64, ARM64, RISC-V) |
| `opencpu-runtime` | Comum aos dois modos: dispatcher, cache de blocos, interface de memória guest |
| `opencpu-user` | Modo usuário: loader ELF, camada de syscalls Linux, snapshot de processo |
| `opencpu-system` | Modo sistema: CPU privilegiada, soft-MMU, dispositivos, snapshot da máquina |

Todos os nomes acima existem no workspace (`crates/`) como placeholders `0.0.0`,
prontos para publicação no crates.io para reservá-los.

### Pacotes (npm, org `@opencpu`)

A org `@opencpu` no npm é só do núcleo: por exemplo, `@opencpu/core` (o núcleo
compilado para Wasm + bindings JS). Os produtos publicam com os nomes deles.

## Primeiro produto (nome provisório: Wemux)

Um runtime para **playground, ensino e sandbox**, concorrente direto do
**WebContainers**. A diferença de proposta:

| | WebContainers | Wemux |
|---|---|---|
| Linguagens | Node.js (reimplementado no navegador) | As principais: Node (no V8 do navegador, ligado aos nossos processos e arquivos), Python, Go, Ruby, PHP, Java, Rust, C/C++… |
| Como roda | Runtime Node próprio, sem binários nativos | Binários Linux **sem modificação**, traduzidos pelo OpenCPU |
| Extensões nativas | Não (só Wasm/JS) | Sim (`numpy`, `sharp`, `bcrypt`, drivers de banco…) |

### Dois modelos de execução

O produto terá **dois modelos**, construídos sobre o mesmo núcleo. Isso serve a
dois mercados e permite medir, com benchmarks lado a lado, o custo e o ganho de
cada abordagem.

| | **Modelo leve** (modo usuário, `opencpu-user`) | **Modelo completo** (modo sistema, `opencpu-system`) |
|---|---|---|
| O que roda | Só o processo da linguagem, sobre uma camada de syscalls própria (estilo `qemu-user`) | Uma máquina virtual inteira com o **Linux oficial** sem modificação |
| Quem atende syscalls | A camada do OpenCPU, em Rust/Wasm | O kernel Linux guest, sobre hardware emulado |
| Compatibilidade | Parcial: o que os runtimes usam de fato | Total: systemd, `/proc`, cgroups, bancos de dados, Docker-like |
| Peso | Imagem e snapshot pequenos, abertura quase instantânea | Imagem e snapshot maiores (kernel + RAM), syscalls mais caras |
| Mercado | Playgrounds, ensino, documentação interativa, sandboxes embutidas | Ambientes de desenvolvimento completos, cursos de Linux/DevOps, apps que precisam de um sistema real |
| Concorre com | WebContainers | WebVM/CheerpX, v86, container2wasm |

O **modelo completo** emula uma placa de referência (começando por RISC-V
`virt`: CPU com modos M/S/U, MMU Sv39/Sv48, CLINT/ACLINT, PLIC, UART 16550 e
dispositivos virtio) e boota OpenSBI + Linux oficial. Compilar o kernel para Wasm
(abordagem do unkernel) fica descartado por enquanto: manter um porte do kernel
é um projeto à parte.

O que é **compartilhado** entre os dois: decoders, lifters, IR, otimizações,
backends, dispatcher e cache de blocos. O que é **específico**:

- Modo usuário: loader ELF, camada de syscalls, sistema de arquivos virtual, `fork`/`execve` emulados.
- Modo sistema: instruções privilegiadas e CSRs no lifter (P2 em
  [requisitos-cpu.md](requisitos-cpu.md)), soft-MMU com TLB, interrupções,
  dispositivos e firmware.

Para isso funcionar, o núcleo precisa desde o início de uma **interface de
memória trocável** (base + offset no modo usuário, soft-MMU no modo sistema) e
de um **cache de blocos indexado por `(pc, modo, privilégio)`**.

Pontos que a camada de syscalls do modelo leve terá de resolver cedo, porque os
runtimes dependem deles: múltiplos processos (`fork`/`execve` para `npm`, `pip`
e shells), threads (Node, Go, Java), `epoll`/`poll`, sockets (servidores de dev
em `localhost`, expostos ao navegador) e um sistema de arquivos virtual.

### Imagens especializadas e congeladas

Nos dois modelos, cada linguagem tem uma **imagem pré-configurada e congelada**,
como uma microVM restaurada de um snapshot (o modelo do Firecracker): ela abre
**já inicializada**, sem boot e sem esperar o runtime carregar.

```
build (CI, uma vez por versão)                 execução (navegador do usuário)
──────────────────────────────                 ───────────────────────────────
rootfs mínimo da linguagem                     baixa snapshot + rootfs (CDN, cache)
  └─► sobe o runtime (node, python…)           restaura o estado congelado
  └─► aquece (imports, cache de módulos)  ──►  overlay gravável (memória / OPFS)
  └─► congela: snapshot do estado              pronto em milissegundos
```

| Parte da imagem | Modelo leve | Modelo completo |
|---|---|---|
| Sistema de arquivos | rootfs só com o runtime da linguagem | Disco com distro mínima + runtime |
| Snapshot | Processo: memória, registradores, fds, cwd, ambiente | Máquina: RAM inteira, CPU(s), estado dos dispositivos |
| Overlay gravável | Alterações do usuário, em memória ou OPFS | Idem, como disco virtio |

O rootfs/disco é somente leitura, em formato que permite baixar sob demanda por
range requests (estilo erofs/squashfs), com cache no navegador.

Consequências para o núcleo e o runtime:

1. **O estado de execução precisa ser serializável e portável**: `CpuState`,
   memória guest e o estado da camada de syscalls ou dos dispositivos. O cache
   de código traduzido **não** entra no snapshot: é regenerado no destino (ou
   distribuído à parte, pré-traduzido, como otimização futura).
2. **Restaurar tem que ser barato**: memória guest mapeada sob demanda
   (copy-on-write a partir do snapshot) em vez de copiar tudo na abertura.
3. **Determinismo no build**: a imagem gerada em CI precisa ser reproduzível.

### Benchmarks

A mesma imagem de linguagem, nos dois modelos, medida contra referências
externas. Ter os dois modelos é o que torna essa comparação possível.

| Métrica | O que mede |
|---|---|
| Tempo até pronto | Abrir a página → prompt/REPL utilizável (com e sem cache) |
| Download | Bytes baixados até ficar pronto (imagem + snapshot + núcleo) |
| Memória | Pico de memória da aba |
| Syscalls | Latência de `getppid`, `read` de 64 B, `write`+`read` em pipe |
| Processos | `fork` + `exit` + `wait`; `execve` de um binário pequeno |
| CPU | Loop no shell, `sort`, CoreMark ou equivalente, SHA-256/AES em OpenSSL |
| Fluxo real | `npm install` de um projeto pequeno, `pip install` de um pacote puro, testes de um app exemplo |

Referências de comparação: execução nativa, `qemu-user`, `qemu-system`,
WebContainers (só Node) e, quando possível, unkernel e WebVM. Medir sempre no
Node e em pelo menos dois navegadores (Chromium e Firefox).

### Primeira ISA guest

**RISC-V (RV64GC)** para validar o núcleo: o formato é o mais simples, a
arquitetura privilegiada e a placa `virt` são as mais fáceis de emular, e Debian
(desde o 13) e Alpine têm portes oficiais em riscv64. Isso dá pacotes reais sem
precisar de x86 logo de início. AArch64 vem em seguida pelo tamanho do
ecossistema; x86-64 por último, pela complexidade.

## Cenário e diferencial

| Projeto | Abordagem | Licença / modelo |
|---|---|---|
| WebContainers (StackBlitz) | Reimplementa Node.js no navegador; não roda binários nativos | Proprietário; licença comercial para uso em produção |
| CheerpX / WebVM (Leaning Technologies) | JIT de x86 para Wasm | Proprietário, licença comercial |
| v86 | Emula um PC x86 inteiro | BSD |
| container2wasm | Emulador + container compilados para Wasm | Apache-2.0 |
| unkernel (kwemu) | Linux compilado para Wasm + CPU aarch64 emulada com JIT | SDK MIT; kernel GPL |
| QEMU (TCG) / Unicorn | Tradução genérica, mas em C, monolítica, difícil de embutir e não voltada à web | GPL |

**Diferencial do OpenCPU:** infraestrutura **modular, embutível, em Rust**, com IR
documentada e **Wasm como backend de primeira classe**, o que nenhuma
infraestrutura genérica oferece hoje. O Wemux é a vitrine; o núcleo serve
também a outras comunidades (compatibilidade x86↔ARM, emuladores, embarcados,
segurança, pesquisa em ISAs).

## Modelo de negócio — hipóteses

Rodar no dispositivo elimina o custo de **computação**, mas não elimina tudo.
O que ainda precisa de servidor é onde está a receita:

- **Rede:** navegadores não abrem sockets TCP, então o guest precisa de um proxy
  (ex.: protocolo Wisp).
- **Distribuição:** imagens de sistema e espelho/cache de pacotes servidos por CDN.
- **Persistência e colaboração:** sincronizar disco entre dispositivos,
  compartilhar ambientes, snapshots.

Hipótese de modelo **open core**:

- Núcleo de tradução (IR, decodificadores, lifters, otimizador, interpretador,
  backends) sob Apache-2.0, para gerar adoção e comunidade.
- Plataformas (`opencpu-runtime`, `opencpu-user`, `opencpu-system`,
  `opencpu-wasm`, CLI) sob AGPL-3.0 ou licença comercial (licença dupla, com
  CLA dos contribuidores): quem quiser embutir em produto fechado paga.
- Serviços (imagens, snapshots, wheels pré-compilados, CDN, proxy) proprietários,
  com termos de serviço próprios (incluindo a proibição de usá-los para criar
  um serviço concorrente).
- Pago: SDK com infraestrutura gerenciada (proxy de rede, CDN de imagens,
  sincronização), plano empresarial para plataformas de ensino e playgrounds,
  suporte e SLA. Os modos de rede e as chaves de API estão em
  [Rede e contas](#rede-e-contas-decidido-em-2026-12-05).

## Rede e contas (decidido em 2026-12-05)

O OpenCPU roda inteiro no dispositivo; o que custa servidor é a saída para a
internet a partir do navegador, que não abre sockets. Por isso a rede tem
quatro modos, e o pago é o único que usa infraestrutura da Atlantic:

| Modo | Como sai | O que alcança | Custo para a Atlantic |
|---|---|---|---|
| Local (CLI) | Sockets da máquina (`HostNet`) | Tudo | Zero |
| Navegador, grátis | Ponte pelo `fetch()` do próprio navegador: DNS falso para guardar o nome, TLS terminado dentro do Wasm com uma CA gerada por sessão e instalada na imagem, o pedido HTTP refeito com `fetch()` | HTTP(S) para servidores com CORS (registros de pacotes, CDNs, muitas APIs); nada de TCP cru nem UDP | Zero |
| Navegador, plano cloud | Proxy Wisp da Atlantic (`WispNet`) | Tudo (TCP, UDP/DNS), sem CORS | Pago pelo cliente |
| Navegador, self-hosted | Proxy Wisp do cliente (`proxy/`, AGPL ou licença comercial) | Tudo | Zero |

O SDK nasce com contas e chaves de API, mas **nenhuma chave secreta vai para
o navegador** (qualquer visitante a copiaria):

- **Chave secreta** (`sk_…`): só no servidor do cliente. Cria **tokens de
  sessão** curtos (`POST /v1/sessions`), com escopo (origens, recursos como
  rede e imagens, cotas) e validade de minutos. O SDK recebe o token, ou uma
  função que busca um novo quando o atual expira.
- **Chave publicável** (`pk_…`): para sites sem servidor (documentação,
  playgrounds estáticos). Vale só nas origens cadastradas e com cotas
  baixas, porque a origem pode ser forjada fora de um navegador.
- O proxy verifica o token sozinho (assinatura Ed25519, sem consultar banco a
  cada conexão) e conta bytes e tempo de conexão por conta. O token vai no
  subprotocolo do WebSocket, que o navegador deixa definir, e não na URL,
  que acaba em logs.
- Self-hosted: o mesmo proxy aceita tokens de um emissor do próprio cliente
  (a chave pública dele) ou funciona sem autenticação numa rede fechada; o
  SDK só muda a URL.
- Código aberto: o cliente do SDK, a ponte pelo `fetch()` e a verificação de
  tokens no proxy. Fechado: o serviço de contas, a emissão de chaves, a
  cobrança e o painel.

Planos (hipótese): grátis (local e ponte pelo `fetch()`), pago (rede pelo
proxy da Atlantic com cotas, imagens e snapshots hospedados), empresarial
(self-hosted com licença comercial, SLA). A infraestrutura da Cloudflare
(Workers) serve no máximo para um plano de entrada, com seus limites
declarados: 6 conexões simultâneas por WebSocket, sem acesso a sites atrás
da própria Cloudflare, sem UDP.

## Riscos

1. **Nome:** já existe o **OpenCPU para R** (`opencpu.org`, pacote `opencpu` no
   CRAN), um servidor de API para R. Avaliar conflito de marca e de busca antes
   de investir em branding. O nome está livre no crates.io (verificado em
   2026-12-02) e a org `opencpu` no npm já é nossa.
2. **Desempenho:** código emulado fica bem atrás do nativo em tarefas de CPU
   pesada. O JIT para Wasm é obrigatório para o produto ser viável.
3. **Limites do navegador:** memória Wasm32 (4 GiB), dependência de recursos
   recentes (JSPI, threads com isolamento cross-origin), sem sockets diretos.
4. **Concorrência com vantagem de anos** (StackBlitz, Leaning Technologies).
5. **Escopo:** generalidade custa caro. Regra do projeto: **arquitetura geral,
   entrega vertical** — um caminho completo funcionando antes de abrir o próximo.

## Roteiro

| Fase | Entrega | Critério de pronto |
|---|---|---|
| 0 | `opencpu-decode-riscv` + `opencpu-ir` + `opencpu-lift-riscv` + `opencpu-interp` | Testes do decoder batem com `objdump`; riscv-tests passando no interpretador |
| 1 | `opencpu-backend-wasm` + `opencpu-runtime` | "Hello world" RV64 estático rodando no Node e no navegador |
| 2a | Modelo leve: camada de syscalls, loader ELF, sistema de arquivos virtual | Shell busybox interativo no navegador, sem kernel |
| 2b | Modelo completo: modos M/S/U, soft-MMU Sv39, CLINT, PLIC, UART, virtio-blk | OpenSBI + Linux oficial bootando até o shell no navegador |
| 3 | Snapshot/restore nos dois modelos + primeira imagem congelada (Python ou Node) | A mesma imagem abre já inicializada nos dois modelos |
| 4 | Suíte de benchmarks | Tabela comparativa dos dois modelos contra nativo, QEMU e WebContainers |
| 5 | SDK JS do produto + playground público | Página que roda Node e Python, embutível por terceiros, com escolha do modelo |
| 6 | Mais imagens (Go, Ruby, PHP, Java…), Cranelift, AArch64, x86-64 | Conforme a demanda dos usuários |

## Questões em aberto

1. ~~Licença do núcleo~~: decidido (Apache-2.0 no núcleo, AGPL-3.0 + comercial
   nas plataformas; ver [LICENSING.md](../LICENSING.md)). Falta redigir o
   contrato comercial e o CLA, com advogado.
2. Nome definitivo do primeiro produto.
3. Quais recursos ficam no núcleo aberto e quais no produto pago (ex.: as
   imagens congeladas e a infraestrutura de distribuição são candidatas a produto).
4. ISA das imagens: RISC-V valida o núcleo, mas os binários e pacotes mais
   testados das linguagens são x86-64 e AArch64. Quando migrar?

Detalhes técnicos de CPU para o design da IR: [requisitos-cpu.md](requisitos-cpu.md).
Roadmap detalhado do modo usuário, do estado atual até todas as linguagens:
[roadmap.md](roadmap.md).
