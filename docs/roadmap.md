# Roadmap do modo usuário

Do estado atual até o **modelo leve** (`opencpu-user`) rodar as principais
linguagens por completo: interpretador, gerenciador de pacotes, testes e
servidores de desenvolvimento. É o detalhamento das fases 1, 2a e 3 do
[roteiro em visao.md](visao.md#roteiro), só do lado do modo usuário. O modelo
completo (modo sistema) tem roadmap próprio.

Regra que vale para tudo abaixo: **arquitetura geral, entrega vertical**. Cada
etapa termina com um programa real funcionando e um teste que compara a saída
com a de um Linux de verdade (qemu-riscv64), como já fazemos.

## Onde estamos (2026-12-05)

| Área | Estado |
|---|---|
| CPU | RV64GC completo (I, M, A, F, D, C, Zicsr, Zifencei). Decoder validado contra o `llvm-mc`; riscv-tests oficiais passando |
| Execução | Interpretador da IR com otimizador, e **JIT para Wasm**: blocos quentes viram módulos WebAssembly (wasmtime no CLI, o motor do navegador na web). Código inteiro a 2,8× do qemu (`cpu`: 220 M instruções/s), ponto flutuante e memória a 6-9× (helpers) |
| Snapshots | O sistema inteiro salvo e restaurado (`opencpu snapshot`, `run --snapshot`, `GuestProcess.fromSnapshot`): Python com módulos importados volta em dezenas de milissegundos |
| Binários | ELF estático, static-pie e **dinâmico** (`ld-musl` + `.so`) |
| Processos | `fork`/`vfork`, `execve` (ELF e `#!`), `wait4`, grupos e sessões, escalonador round-robin |
| Threads | `clone` com `CLONE_THREAD`, `futex` completo (wait/wake/requeue/wake-op, bitset, timeout), TLS, `pthread_join`, sinais por thread, `exit_group`; uma thread por vez, sem paralelismo |
| Sinais | Handlers, máscaras, `sigsuspend`, `SA_RESTART`/`EINTR`, `SIGCHLD`, `SIGPIPE`, Ctrl-C no grupo em primeiro plano; handlers para falhas (`SIGSEGV`/`SIGILL`/`SIGTRAP` com `si_addr` e `si_code`), `sigaltstack` e `SA_ONSTACK`, `siginfo` completo (`si_pid`, `si_status`, `si_value`), sinais de tempo real enfileirados, `sigqueue` |
| Memória | Áreas (VMAs) com permissões e páginas criadas no primeiro acesso, `mprotect`, `mremap`, `MAP_SHARED` com escrita no arquivo, `madvise`, `/proc/self/maps`, copy-on-write no `fork`, TLB de software |
| Arquivos | Sistema de arquivos em memória, de um tar ou de uma imagem lida sob demanda (`opencpu image`), com as mudanças salvas à parte (`Fs::save_files`); pipes, `ppoll`, `/dev`, `/proc` mínimo, terminal com disciplina de linha |
| E/S por eventos | `epoll` (level, edge, one-shot), `poll`/`select`, `eventfd`, `timerfd`, `signalfd`, `sigtimedwait`, `setitimer` e timers POSIX, `O_NONBLOCK` em tudo |
| Rede | Sockets Unix (stream e datagrama, por caminho, abstratos e `socketpair`, passagem de fds) e TCP/UDP em loopback (IPv4 e IPv6), em `poll`/`epoll`; rede externa no CLI (TCP e UDP pela rede da máquina, DNS em 10.0.2.3, a máquina em 10.0.2.2, como no qemu) e no navegador (proxy Wisp num WebSocket, DNS por HTTPS); servidores do guest abertos numa aba (`port/N/`, via Service Worker) e publicados pelo CLI (`-p`) |
| Programas reais | BusyBox (applets e `sh` interativo), C com musl e pthreads, **Python 3.14 do Alpine** (sqlite, zlib, ctypes, subprocess, `threading`, `asyncio`), **Ruby 4.0** (threads, fibers, JSON, YAML, OpenSSL) e **Go 1.27** (`go`, `gofmt`, `go doc` e programas com goroutines, timers, `panic` de ponteiro nulo e preempção). `go build` compila e roda o programa dentro do guest em 17,5 min |
| Navegador | Wasm + Web Worker + terminal React: o shell do BusyBox com sistema de arquivos vindo de uma imagem lida por range requests e os arquivos do usuário guardados em OPFS (`vi`, pipes, Ctrl-C, redimensionamento), Python de um snapshot sobre a imagem dele, e programas C interativos |

Falta para "completo", em uma frase: **rede,
fidelidade fina de Linux, integração com o navegador e velocidade (JIT)**.

## Decisões que moldam o roadmap

1. **Node.js roda no V8 do navegador**, não emulado. Emular o binário `node`
   seria um interpretador emulando um motor JIT, o pior caso de desempenho. O
   JavaScript roda direto no V8; as APIs do Node (`fs`, `child_process`,
   `process`, `net`) são uma camada em JS ligada ao **mesmo** sistema de
   arquivos e à **mesma** tabela de processos do `opencpu-user`. Um `sh`
   emulado que roda `node` cai nessa camada, e um `child_process.spawn("python3")`
   cai no emulador. Limitação: addons nativos (`.node`) só em versão Wasm, como
   no WebContainers.
2. **Mesma regra para outras linguagens com JIT próprio** (Java, .NET): rodar
   em modo interpretado (`-Xint`) serve para compatibilidade, mas o produto
   só fica bom com o nosso JIT ou com uma alternativa nativa do navegador
   (ex.: Java via CheerpJ-like, fora de escopo por enquanto).
3. **Threads do guest sem paralelismo real no início.** As threads de um
   processo são tarefas do nosso escalonador, num único Web Worker. É simples,
   determinístico e não exige `SharedArrayBuffer`. Paralelismo real (um
   Worker por thread, memória compartilhada) vem depois do JIT, se medir que
   compensa.
4. **Imagens do Alpine (musl) em riscv64.** Pacotes reais, sem recompilar. A
   troca para AArch64/x86-64 é outra frente (ver visao.md, questões em aberto).

## As frentes de trabalho

Cada frente tem entregas pequenas (U = modo usuário, B = navegador, N = Node,
P = desempenho, I = imagens). Tamanho: **P** (dias), **M** (1-2 semanas),
**G** (semanas). Não são datas: servem para ordenar.

### U — Compatibilidade de Linux

| # | Entrega | Destrava | Tam. |
|---|---|---|---|
| U1 | ✅ Linkagem dinâmica, `/proc` mínimo, `sysinfo`, `sched_getaffinity` | Python e quase todo pacote do Alpine | — |
| U2 | ✅ **Memória sob demanda (VMAs)**: `mmap` só reserva; a página nasce no primeiro acesso. Permissões por página (`PROT_NONE`, só leitura, execução), `mprotect` real, `mremap`, `MAP_SHARED` gravando no arquivo, `madvise(DONTNEED)`, `/proc/self/maps` | Go e Java (reservam GBs de endereço), guard pages, programas que detectam W^X | M |
| U3 | ✅ **Threads**: `clone` com `CLONE_VM`/`CLONE_THREAD`/`CLONE_SETTLS`/`CLONE_CHILD_CLEARTID`, espaço de endereçamento compartilhado entre tarefas, `futex` (wait/wake/requeue, bitset, timeout), `set_tid_address`, `exit` de thread, `tgkill`, sinais por thread, `exit_group` matando todas | Ruby, Go, Java, Rust, Python com `threading`, OpenSSL/sqlite com threads, `make -j` | G |
| U4 | ✅ **E/S por eventos e timers**: `epoll`, `eventfd`, `timerfd`, `signalfd`, `select`/`pselect6`, `poll` em todo tipo de fd, `alarm`/`setitimer`/`timer_create`, `O_NONBLOCK` coerente em tudo | Event loops (asyncio, libuv, Go netpoller, Ruby, PHP-FPM), `timeout`, `watch` | M |
| U5 | ✅ **Sinais completos**: handlers para falhas (`SIGSEGV` com `si_addr` e `SEGV_MAPERR`/`SEGV_ACCERR`, `SIGILL`, `SIGTRAP`; falha bloqueada ou ignorada mata), `sigaltstack` real com `SA_ONSTACK` (estouro de pilha tratado nela), `siginfo` de `kill`/`tkill`/`sigqueue`/`SIGCHLD`/timers, sinais de tempo real enfileirados, preempção de uma thread em laço por `SIGURG`. No RISC-V divisão por zero não gera `SIGFPE` | Go (nil pointer vira panic), JVM, programas que tratam falhas | M |
| U6 | **Job control e PTYs**: `SIGTSTP`/`SIGCONT`/`SIGTTIN`, estados parado/continuado no `wait4` (`WUNTRACED`), `fg`/`bg`/`jobs`; `/dev/ptmx` e `/dev/pts` para programas que abrem terminais (`script`, `tmux`, `vim :terminal`, `expect`) | Shell interativo completo, editores | M |
| U7 | ✅ **Rede local**: `socket` AF_UNIX (stream, dgram, `socketpair`, nomes por caminho e abstratos, passagem de fds com `SCM_RIGHTS`, `SO_PEERCRED`) e AF_INET/AF_INET6 em loopback (`bind` com portas efêmeras, `listen`/`accept4`/`connect`, `sendmsg`/`recvmsg`, opções), dentro do sistema. **Medido:** o `socktest.c` sai idêntico ao qemu; o Python sobe um `http.server` numa thread e o `urllib` o consulta em 127.0.0.1 (44 s, quase todos importando os módulos de HTTP). Ainda não: `SOCK_SEQPACKET`, backlog aplicado | Servidores e clientes no mesmo sandbox, bancos (sqlite já vai; Postgres/Redis precisam), testes de apps web | G |
| U8 | **Rede externa**: 🟡 parte 1 ✅ no CLI: chamadas de rede no trait `Host` (`tcp_connect`, `udp_open`, `net_send`, `net_recv`, `net_poll`, `net_shutdown`, `net_close`, que nunca bloqueiam) e o `HostNet` sobre `std::net`, com os endereços da rede de usuário do qemu (guest 10.0.2.15, máquina 10.0.2.2, DNS 10.0.2.3 repassado ao resolvedor da máquina; `/etc/resolv.conf` e `/etc/hosts` em todo sistema de arquivos). **Medido:** o `nettest.c` (TCP bloqueante e não bloqueante, recusa com `SO_ERROR`, `epoll` edge, 1 MB de eco com os dois sentidos cheios, UDP) sai idêntico ao qemu, nos testes e no CLI (0,2 s); esperando 2 s pela rede, o CLI usa 0,08 s de CPU. Na internet de verdade, pelo CLI: `busybox nslookup` e `busybox wget` de example.com (0,06 s cada); o Python do Alpine resolve nomes, baixa por HTTP e abre HTTPS com o OpenSSL do guest (inclusive pypi.org) em 3,6 s, fora os 31 s de iniciar e importar o `ssl`. Parte 2 ✅ localmente: o `WispNet` leva as mesmas chamadas por um proxy [Wisp](https://github.com/MercuryWorkshop/wisp-protocol) (v2 com confirmação de abertura e UDP, mais a extensão 0xF0 do OpenCPU para meio-fechamento), num WebSocket que o host abre; `proxy/` tem o servidor (Cloudflare Worker com `connect()`, e um servidor Bun para desenvolvimento), com DNS por HTTPS, lista de portas e origens. Conexões de fora entram no guest (`Process::inbound_connect`): o CLI publica portas (`-p 8080:8000`) e o playground abre servidores do guest numa aba (`port/8000/`, por um Service Worker que leva o HTTP ao worker do guest). **Medido:** o `nettest.c` pelo Wisp (proxy dentro do teste) sai idêntico ao qemu; no navegador, `nslookup` e `wget` de example.com pelo proxy Bun, e uma página servida pelo `nc -l` do guest aberta numa aba; pelo CLI, `python3 -m http.server` do Alpine publicado com `-p` responde ao `curl` da máquina em 20-54 ms por requisição (fica pronto em 45 s, o tempo de iniciar o Python). Falta: deploy e validação do Worker na Cloudflare (o `connect()` não alcança IPs da própria Cloudflare, o que pode afetar registros como o do npm), respostas em streaming e WebSocket para servidores do guest (HMR do Vite), navegação para caminhos absolutos fora do escopo do Service Worker | `pip install`, `gem install`, `go get`, `cargo fetch`, abrir o app de desenvolvimento numa aba | G |
| U9 | **Fidelidade de arquivos**: permissões e donos (root e usuário), `flock`/`fcntl` locks, `/etc/passwd`/`group`, `inotify` (para hot reload), `statfs`, `fallocate`, `copy_file_range`/`sendfile`, `/proc` ampliado (`self/stat`, `self/status`, `mounts`, `loadavg`, `uptime`) | Gerenciadores de pacotes (`apk`, `pip`, `npm` com locks), ferramentas de build, watchers | M |
| U10 | **Recursos e contabilidade**: `getrusage`/`times`/`clock_gettime(CPUTIME)` com valores reais, rlimits aplicados, `prctl` básico, `getcpu`, limites de memória por processo | `time`, benchmarks, programas que se autoajustam | P |

### P — Desempenho

Sem isso o produto não é viável: Python leva ~8 s só para abrir.

| # | Entrega | Ganho esperado | Tam. |
|---|---|---|---|
| P1 | ✅ Memória rápida: TLB de software na frente de uma tabela de páginas com hash rápido, loads e stores sem passar pelo caminho genérico; hash rápido no cache de blocos. **Medido:** 6-21% nos programas que só calculam (o custo agora está no interpretador, não na memória) e 2,4× no teste do Python (de 142 s para 60 s, por não copiar arquivos inteiros a cada `mmap`) | 1,5-2× no interpretador | P |
| P2 | ✅ Encadeamento de blocos e cache de tradução por página, invalidação fina (`munmap`, `mprotect`, `mremap` por página; `fence.i` só nas páginas de código escritas). **Medido:** sem ganho no interpretador (o custo está nas operações), é a base do JIT | Menos despachos; base para o JIT | M |
| P3 | ✅ Otimizações da IR (`opencpu-opt`): encaminhamento de registradores, propagação de constantes, escritas de registrador mortas (mantendo falhas precisas), código morto. **Medido:** 1,3× no interpretador (`cpu` 53→40 s, `fp` 14,3→11,2 s); o laço de hash passa de 39 para 26 operações | 1,5-3× | M |
| P4 | ✅ **JIT para Wasm** (`opencpu-backend-wasm`): blocos executados 50 vezes são compilados em lotes, um módulo por lote, com registradores em locais e tail calls entre blocos. **Medido:** `cpu` 53→4,4 s (2,8× do qemu), `sha256sum` 152×→7× do qemu, `fp` 9× do qemu; no navegador `cpu` roda em 6,4 s. Próximos: TLB inline no código gerado, regiões maiores (traces) | 10-30×: meta de ficar a 2-5× do qemu | G |
| P5 | Cranelift para o CLI nativo | Paridade com qemu fora do navegador | M |
| P6 | ✅ **Snapshot e restauração**: `Process::snapshot` grava o sistema inteiro (todos os processos e threads, memória com as páginas compartilhadas entre processos, sistema de arquivos, descritores, pipes, `epoll`/`eventfd`/`timerfd`/`signalfd`, sinais, timers, terminal) num formato próprio, e `Process::restore` o retoma, com os relógios monotônicos continuando de onde pararam; o cache de tradução e o código do JIT são refeitos. `opencpu snapshot` roda o programa num terminal virtual até ele pedir teclado (digitando antes o que `--type` disser) e grava, com ambiente limpo; `opencpu run --snapshot` e `GuestProcess.fromSnapshot` retomam. **Medido:** Python 3.14 do Alpine com `json`, `ssl` e `sqlite3` importados: snapshot de 53,8 MB (19 MB com gzip, 15 MB com zstd; a imagem tar sozinha tem 13,6 MB com gzip), restaurado em 42 ms no CLI e 15-50 ms no navegador; do lançamento do CLI à primeira resposta, 0,101 s, contra 15,8 s partindo do zero e 2,7 s do qemu-riscv64 (27× mais rápido que o qemu; `bench/python.py`). Sobre uma imagem (B6), o snapshot guarda só o que mudou: 4,0 MB. Ainda não: sockets abertos (o snapshot recusa), blocos quentes compilados logo ao restaurar (a primeira digitação no REPL ainda passa pelo interpretador) | Python pronto em milissegundos, sem pagar os 100 M instruções de inicialização | M |
| P7 | ✅ JIT entre processos: blocos identificados por endereço e bytes do código, contagem de execuções e código compilado compartilhados por todos os processos; acima de 100 mil blocos compilados o JIT recomeça e libera a memória. Com `fallocate` e `flock`, o `go build` completa. **Medido:** `go build` de um programa com goroutines **17,5 min** (antes não terminava em 1 h e passava de 2 GB; 1,3 GB agora; qemu: 1,5 min com 12 núcleos, 5,4 min de CPU); 20 execuções de `gofmt` 3,8 s → 2,0 s | Ferramentas de build (`go build`, `make`, `gcc`), shells que rodam muitos programas | M |

### B — Navegador

| # | Entrega | Tam. |
|---|---|---|
| B5 | ✅ `busybox sh` no terminal React: imagem tar baixada, sistema de arquivos montado no worker, Ctrl-C, redimensionamento, timers | P |
| B6 | ✅ **Imagens lidas sob demanda e arquivos persistentes**: formato próprio (`opencpu image`, `Image`): cabeçalho, índice zstd com a árvore inteira e o conteúdo dos arquivos em chunks zstd de 256 KiB, identificado por SHA-256. Montar lê só o índice; um arquivo (`NodeKind::Stored`) é lido quando um programa o abre, executa ou mapeia, pelo novo `Host::image_read` (a chamada de sistema espera enquanto o chunk chega, sem bloquear o host). No navegador, range requests com pedaços vizinhos juntos e guardados no Cache Storage pelo id da imagem. Por cima, as mudanças do usuário: `Fs::save_files` guarda só o que mudou em relação à imagem e o playground grava em OPFS (o shell volta com os arquivos depois de recarregar; um botão apaga). Snapshots sobre uma imagem citam os arquivos dela por número, listam no começo os que a restauração precisa e saem comprimidos. **Medido:** imagem do Python 12,3 MB (o tar com gzip: 13,5 MB; índice de 12 KB); o Python lê 7,4 MB dela para responder a primeira linha; snapshot no prompt 4,0 MB (era 53,8 MB); no navegador, o primeiro acesso baixa 4 MB do snapshot + 6 MB da imagem e restaura em 0,4-0,5 s, os seguintes leem do cache e abrem em ~0,3 s (descomprimir o snapshot no Wasm leva 130 ms); o shell abre em 40 ms com a imagem de 0,66 MB. No CLI (`bench/python.py`), do snapshot sobre a imagem à primeira resposta: 0,223 s (qemu iniciando o Python: 2,78 s; antes, com o snapshot de 48,8 MB guardando tudo: 0,101 s; a diferença é descomprimir). Ainda não: páginas de arquivos mapeados sob demanda (a restauração lê as bibliotecas mapeadas inteiras), descompressão nativa do navegador, overlay incremental (hoje a árvore é regravada inteira a cada salvamento, poucos KB) | M |
| B7 | SDK JS (`@opencpu/...`): API para montar arquivos, rodar comandos, ler saída, expor portas; base do produto (Wemux). Nasce com contas: token de sessão criado pelo servidor do cliente com a chave secreta, ou chave publicável presa a origens; o modo de rede escolhido no SDK (ponte pelo `fetch()`, proxy da Atlantic, proxy próprio). Ver [Rede e contas](visao.md#rede-e-contas-decidido-em-2026-12-05) | M |
| B8 | Várias abas/terminais sobre a mesma máquina; editor de arquivos ligado ao sistema de arquivos | P |
| B9 | **Ponte de rede pelo `fetch()`** (rede grátis no navegador, sem proxy): DNS falso que guarda o nome, TLS terminado no Wasm com CA por sessão instalada na imagem, pedidos HTTP refeitos com `fetch()`. Alcança só HTTP(S) com CORS. Critério: `pip install requests`, `apk add` e `npm install` no navegador sem proxy, medindo o que passa | M |
| B10 | Autenticação no proxy: tokens de sessão Ed25519 no subprotocolo do WebSocket, cotas e contagem por conta; o mesmo proxy self-hosted com o emissor do cliente | P |

### N — Node.js no V8

| # | Entrega | Tam. |
|---|---|---|
| N1 | Runtime JS com módulos (`require`/ESM), `process`, `fs` (síncrono e assíncrono) e `path` sobre o sistema de arquivos do `opencpu-user` | M |
| N2 | `child_process` ligado à tabela de processos (Node chama `sh`, `python3`; o `sh` emulado chama `node`), stdio por pipes compartilhados | M |
| N3 | `net`/`http` sobre os sockets do U7, portas expostas pelo U8 | M |
| N4 | `npm install` (registro via proxy do U8), `npx`, Vite/Next em modo dev | G |

### I — Imagens e linguagens

Cada imagem é um rootfs do Alpine riscv64 com a linguagem e as ferramentas
dela, congelado depois de aquecido (P6). O critério de pronto de cada uma
vira teste automatizado comparando com o qemu.

| Linguagem | Como roda | Depende de | Critério de pronto |
|---|---|---|---|
| Shell, coreutils, Lua, Perl, SQLite, jq | Binários Alpine | U1 ✅ | Scripts reais e o testsuite do BusyBox |
| **Python** | CPython do Alpine | U1 ✅, U4, U9; U8 para `pip install`; U3 para `threading` | REPL, `pip install` de pacote puro e de wheel nativa (`numpy`), subconjunto do testsuite do CPython |
| **C/C++** | `tcc` (rápido) e `gcc`/`clang` do Alpine | U1 ✅, U2 (o `cc1`/`clang` usam muita memória) | Compilar e rodar um projeto com `make`; `clang` depois do JIT |
| **PHP** | `php-cli` do Alpine | U1 ✅, U4; U7/U8 para `php -S` | `composer install` e um app servido no navegador |
| **Ruby** | MRI do Alpine | U3 (cria threads), U4 | `irb`, `bundle install`, `rails new` em modo leve |
| **Go** | Toolchain Go do Alpine | U2, U3, U4, U5 | `go run`, `go build` e `go test` de um módulo; servidor HTTP exposto |
| **Rust** | `rustc`/`cargo` do Alpine | U2, U3, U9; P4 (o LLVM é pesado demais interpretado) | `cargo build` de um projeto pequeno com dependências locais |
| **Java** | OpenJDK em `-Xint` | U2, U3, U5; P4 | `javac` + `java` de um projeto Maven offline |
| **Node.js** | V8 do navegador (N1-N4) | U7, U8 para a rede | `npm install` + `npm run dev` com Vite, igual ao WebContainers |

## Ordem proposta

```mermaid
flowchart LR
    U1[U1 dinâmico ✅] --> B5[B5 sh no navegador]
    U1 --> P1[P1 memória rápida]
    P1 --> U2[U2 memória sob demanda]
    U2 --> U3[U3 threads]
    U3 --> U4[U4 epoll/timers]
    U4 --> U5[U5 sinais completos ✅]
    U4 --> U7[U7 sockets locais]
    U7 --> U8[U8 rede externa]
    B5 --> B6[B6 FS persistente]
    P1 --> P2[P2 cache/encadeamento] --> P3[P3 otimizações] --> P4[P4 JIT Wasm]
    P4 --> P6[P6 snapshots]
    U8 --> N1[N1-N4 Node no V8]
    B6 --> B7[B7 SDK]
```

Em marcos, cada um com uma demonstração:

1. **Marco 1: Python e shell no navegador.** B5, P1, U9 parcial. Demo: abrir a
   página e ter `sh` e `python3` interativos, com arquivos.
2. ✅ **Marco 2: linguagens com threads.** U2, U3, U4, U5. Ruby e Go rodam com saída idêntica ao qemu (programa Go com goroutines: 11 s com JIT, 164 s interpretado). Demo: Ruby e Go
   rodando (lentos), Python com `threading` e `asyncio`.
3. **Marco 3: velocidade.** P2, P3, P4. Demo: Python abrindo em menos de 1 s
   sem snapshot; tabela de benchmarks a 2-5× do qemu.
4. **Marco 4: rede.** U7, U8. Demo: `pip install requests`, `go get`,
   `php -S` aberto numa aba.
5. **Marco 5: produto.** P6, B6, B7, N1-N4, U6, U10. Demo: playground com
   Python, Node, Go, Ruby, PHP e C, abrindo em milissegundos a partir de
   imagens congeladas, embutível por terceiros.

O JIT pode começar em paralelo a qualquer momento depois do P1: ele não
depende das frentes U, e as frentes U não dependem dele (só ficam mais
lentas de testar).

## Como validamos

- **Contra Linux real**: todo teste novo roda o mesmo binário no qemu-riscv64
  e compara stdout, stderr e status, como hoje (`tests/run.rs`,
  `tests/busybox.rs`, `tests/python.rs`).
- **Suítes externas**, em subconjuntos crescentes: `libc-test` (musl), testes
  de syscalls do LTP, testsuite do BusyBox, testsuite do CPython, `go test`
  da biblioteca padrão.
- **Benchmarks** (`bench/`): cada marco de desempenho atualiza a tabela contra
  nativo e qemu.
- **Pacotes grandes fora do repositório**: como BusyBox e Python, baixados por
  scripts (`tests/*/fetch.sh`) e ativados por variável de ambiente, por
  licença e tamanho.

## Riscos específicos

| Risco | Mitigação |
|---|---|
| Memória do Wasm32 (4 GiB no total) | U2 (só aloca o que é tocado), imagens enxutas, Memory64 quando os navegadores estabilizarem |
| Threads sem paralelismo deixam Go/Java lentos | Aceitável para playground; Workers com memória compartilhada depois do JIT |
| Rede no navegador depende de proxy (sem sockets diretos) | Proxy próprio como parte do produto; cache de pacotes (PyPI, npm) |
| Linguagens com JIT próprio (JVM) dentro do emulador | `-Xint` para compatibilidade; avaliar alternativa por linguagem |
| Escopo enorme | Um marco por vez, cada um com demonstração e testes |
