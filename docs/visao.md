# Visão do OpenCPU

> Status: rascunho de direção do projeto (dezembro de 2026). Decisões marcadas
> como **em aberto** ainda não foram tomadas.

## Em uma frase

**OpenCPU é uma infraestrutura aberta, em Rust, para traduzir código de máquina
de uma CPU para outra, com WebAssembly como alvo de primeira classe.**

**O nome OpenCPU se refere só ao núcleo.** Os produtos construídos sobre ele têm
nomes e marcas próprios. O primeiro (nome provisório **Wemux**) é um runtime
para rodar as principais linguagens de programação inteiramente no dispositivo
do usuário, dentro do navegador, concorrendo diretamente com o WebContainers.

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
└───────────────────────────────┬──────────────────────────────────┘
                                │
┌──────────────────────── Runtime (opencpu-runtime) ───────────────┐
│  dispatcher · cache de blocos · memória guest · camada de syscall │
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
| `opencpu-runtime` | Dispatcher, cache de blocos, memória guest, interface de syscalls |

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
| Linguagens | Node.js (reimplementado no navegador) | As principais: Node, Python, Go, Ruby, PHP, Java, Rust, C/C++… |
| Como roda | Runtime Node próprio, sem binários nativos | Binários Linux **sem modificação**, traduzidos pelo OpenCPU |
| Extensões nativas | Não (só Wasm/JS) | Sim (`numpy`, `sharp`, `bcrypt`, drivers de banco…) |

### Imagens especializadas e congeladas

Em vez de bootar um Linux completo, cada linguagem tem uma **imagem mínima,
pré-configurada e congelada**, como uma microVM restaurada de um snapshot
(o modelo do Firecracker): ela abre **já inicializada**, sem boot.

```
build (CI, uma vez por versão)                 execução (navegador do usuário)
──────────────────────────────                 ───────────────────────────────
rootfs mínimo da linguagem                     baixa snapshot + rootfs (CDN, cache)
  └─► sobe o runtime (node, python…)           restaura memória + CPU + fds
  └─► aquece (imports, cache de módulos)  ──►  overlay gravável (memória / OPFS)
  └─► congela: snapshot do estado              pronto em milissegundos
```

Cada imagem é composta por:

- **rootfs somente leitura**: só o runtime da linguagem e suas dependências, em
  formato que permite baixar sob demanda por range requests (estilo
  erofs/squashfs), com cache no navegador.
- **snapshot do processo**: memória guest, registradores e estado das syscalls
  (fds, diretório atual, variáveis de ambiente) logo após a inicialização.
- **overlay gravável**: as alterações do usuário, em memória ou persistidas em OPFS.

Consequências para o núcleo e o runtime:

1. **O estado de execução precisa ser serializável e portável**: `CpuState`,
   memória guest e estado da camada de syscalls. O cache de código traduzido
   **não** entra no snapshot: é regenerado no destino (ou distribuído à parte,
   pré-traduzido, como otimização futura).
2. **Restaurar tem que ser barato**: memória guest mapeada sob demanda
   (copy-on-write a partir do snapshot) em vez de copiar tudo na abertura.
3. **Determinismo no build**: a imagem gerada em CI precisa ser reproduzível.

### Primeira ISA guest

**RISC-V (RV64GC)** para validar o núcleo: o formato é o mais simples, e Debian
(desde o 13) e Alpine têm portes oficiais em riscv64. Isso dá pacotes reais sem
precisar de x86 logo de início. AArch64 vem em seguida pelo tamanho do
ecossistema; x86-64 por último, pela complexidade.

### Quem responde as syscalls — **direção: camada própria**

Como não vamos rodar um Linux inteiro, a direção é uma **camada de syscalls
própria** (estilo `qemu-user`), cobrindo o que os runtimes das linguagens
realmente usam. As imagens congeladas ajudam aqui: como cada imagem é conhecida,
dá para medir exatamente quais syscalls cada runtime chama e priorizar.

| Opção | Prós | Contras |
|---|---|---|
| **Camada de syscalls própria** (escolhida) | Leve, rápida, snapshots pequenos, controle total do sandbox | Cobertura parcial do Linux; reimplementar `fork`/`execve`, sinais, `/proc`, threads |
| Emular a máquina inteira e bootar o Linux oficial | Fidelidade total | Cada syscall passa por hardware emulado: lento; snapshot inclui o kernel inteiro |
| Kernel Linux compilado para Wasm (abordagem do unkernel) | Fidelidade + syscalls em velocidade Wasm | Manter um porte do kernel é um projeto enorme |

Pontos que a camada própria terá de resolver cedo, porque os runtimes dependem
deles: múltiplos processos (`fork`/`execve` para `npm`, `pip` e shells),
threads (Node, Go, Java), `epoll`/`poll`, sockets (servidores de dev em
`localhost`, exposto ao navegador) e um sistema de arquivos virtual.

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

- Núcleo (`opencpu-*`, `@opencpu/core`) sob licença permissiva (MIT, como hoje),
  para gerar adoção e comunidade.
- Pago: SDK com infraestrutura gerenciada (proxy de rede, CDN de imagens,
  sincronização), plano empresarial para plataformas de ensino e playgrounds,
  suporte e SLA.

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
| 2 | Camada de syscalls, loader ELF, sistema de arquivos virtual | Shell busybox interativo no navegador |
| 3 | Snapshot/restore + primeira imagem congelada (Python ou Node) | Imagem abre já inicializada no navegador, sem boot |
| 4 | SDK JS do produto + playground público | Página que roda Node e Python, embutível por terceiros |
| 5 | Mais imagens (Go, Ruby, PHP, Java…), Cranelift, AArch64, x86-64 | Conforme a demanda dos usuários |

## Questões em aberto

1. Licença do núcleo: manter só MIT, ou MIT/Apache-2.0 (padrão do ecossistema Rust)?
2. Nome definitivo do primeiro produto.
3. Quais recursos ficam no núcleo aberto e quais no produto pago (ex.: as
   imagens congeladas e a infraestrutura de distribuição são candidatas a produto).
4. ISA das imagens: RISC-V valida o núcleo, mas os binários e pacotes mais
   testados das linguagens são x86-64 e AArch64. Quando migrar?

Detalhes técnicos de CPU para o design da IR: [requisitos-cpu.md](requisitos-cpu.md).
