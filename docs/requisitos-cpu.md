# Requisitos de uma CPU para a IR do OpenCPU

Este documento mapeia **tudo o que uma CPU guest pode exigir** de um tradutor
binário, para servir de base ao design da IR do OpenCPU.

Para cada área: o que existe nas arquiteturas reais, onde elas divergem, como o
Cranelift (CLIF) cobre ou não cobre, e o que isso implica para a nossa IR.

Arquiteturas usadas como referência: **x86-64**, **AArch64 (ARM64)**,
**RISC-V (RV64)**. Quando relevante, citamos ARM32/Thumb, MIPS e PowerPC por
apresentarem casos que as três principais não têm.

> Legenda de prioridade
> - **P0**: necessário para o MVP (RV64I em modo usuário)
> - **P1**: necessário para rodar programas reais (libc, FP, atômicos)
> - **P2**: necessário para x86-64/ARM64 completos ou modo sistema
> - **P3**: casos exóticos, só se um guest específico exigir

---

## Sumário

1. [Pipeline e responsabilidades](#1-pipeline-e-responsabilidades)
2. [Estado arquitetural (registradores)](#2-estado-arquitetural-registradores)
3. [Tipos de dados](#3-tipos-de-dados)
4. [Operações inteiras](#4-operações-inteiras)
5. [Flags e códigos de condição](#5-flags-e-códigos-de-condição)
6. [Memória](#6-memória)
7. [Controle de fluxo](#7-controle-de-fluxo)
8. [Exceções, traps e interrupções](#8-exceções-traps-e-interrupções)
9. [Ponto flutuante](#9-ponto-flutuante)
10. [SIMD / vetores](#10-simd--vetores)
11. [Atômicos e modelo de memória](#11-atômicos-e-modelo-de-memória)
12. [Modos de execução e privilégio](#12-modos-de-execução-e-privilégio)
13. [Instruções de sistema e diversas](#13-instruções-de-sistema-e-diversas)
14. [Código auto-modificável e cache de tradução](#14-código-auto-modificável-e-cache-de-tradução)
15. [Modo usuário: syscalls e ABI](#15-modo-usuário-syscalls-e-abi)
16. [Requisitos do decoder](#16-requisitos-do-decoder)
17. [Proposta inicial de construções da IR](#17-proposta-inicial-de-construções-da-ir)
18. [Escopo do MVP](#18-escopo-do-mvp)
19. [Questões em aberto](#19-questões-em-aberto)

---

## 1. Pipeline e responsabilidades

```
bytes ─► decoder ─► Inst (enum por arch) ─► lifter ─► IR OpenCPU ─► backend ─► código host
         (formato)                          (semântica)  (comum)    (Cranelift, interpretador, …)
```

| Etapa | Responsabilidade | Não deve fazer |
|---|---|---|
| Decoder | Bytes → instrução estruturada, tamanho, erros de decodificação | Saber o que a instrução faz |
| Lifter | Instrução → sequência de operações da IR com semântica exata | Saber qual é o host |
| IR | Representação neutra de guest e host, com conceitos de CPU | Depender de detalhes de uma arch específica |
| Backend | IR → código executável (CLIF, interpretador, Wasm…) | Conhecer a arch guest |
| Runtime | Estado da CPU, dispatcher, cache de blocos, memória, syscalls | — |

---

## 2. Estado arquitetural (registradores)

### 2.1 Registradores de uso geral (GPR) — P0

| | x86-64 | AArch64 | RV64 |
|---|---|---|---|
| Quantidade | 16 (`RAX`…`R15`) | 31 (`X0`…`X30`) + `SP`/`XZR` | 32 (`x0`…`x31`) |
| Largura | 64 | 64 | 64 |
| Registrador zero | Não | Código 31 = `XZR` **ou** `SP`, conforme a instrução | `x0` sempre lê 0, escrita descartada |
| Sub-registradores | `AL`, `AH`, `AX`, `EAX`, `RAX` | `Wn` = 32 bits baixos de `Xn` | Não (mas ops `*W` em 32 bits) |

**Regras de escrita parcial (críticas):**

- **x86-64:** escrita em registrador de 32 bits **zera** os 32 bits altos; escrita
  de 8/16 bits **preserva** o restante. `AH`/`BH`/`CH`/`DH` acessam os bits 8..15.
- **AArch64:** escrita em `Wn` **zera** os 32 bits altos.
- **RV64:** instruções `*W` (`ADDW`, `SLLW`…) calculam em 32 bits e **estendem com
  sinal** para 64.

**Implicação para a IR:** acesso a registrador precisa de **largura e offset**
(`read_reg(RAX, bits=8, offset=8)` para `AH`) e de uma política de escrita
explícita: `zext`, `sext` ou `merge`. O registrador zero deve ser resolvido no
lifter (vira constante 0 / escrita descartada), não chegar à IR.

### 2.2 Program counter — P0

- x86-64: `RIP`, não endereçável como GPR, mas usado em endereçamento relativo (`[rip+disp]`).
- AArch64: `PC` não é GPR; `ADR`/`ADRP` e loads literais usam o PC.
- ARM32 (P3): `R15` é GPR; ler o PC devolve `endereço + 8` (ARM) ou `+ 4` (Thumb).
- RV64: `pc` não é GPR; `AUIPC` usa o PC.

**Implicação:** cada instrução na IR deve carregar seu **endereço guest**. O PC
"atual" é uma constante no momento da tradução, e só é gravado no estado em
saídas de bloco e pontos de exceção.

### 2.3 Stack pointer — P0

- x86: `RSP` é GPR comum, mas `PUSH`/`POP`/`CALL`/`RET` o usam implicitamente.
- AArch64: `SP` é separado, com exigência de alinhamento em 16 bytes (pode gerar falha).
- RISC-V: `x2` por convenção, sem tratamento especial no hardware.

### 2.4 Registradores de ponto flutuante e vetor — P1

| | x86-64 | AArch64 | RV64 |
|---|---|---|---|
| Escalar FP | XMM (SSE) + pilha x87 (`ST0`…`ST7`, 80 bits) | `V0`…`V31` (vistos como `Bn/Hn/Sn/Dn/Qn`) | `f0`…`f31` (F/D) |
| Vetor | `XMM` 128, `YMM` 256, `ZMM` 512 + `K0`…`K7` (máscaras AVX-512) | `V0`…`V31` 128 bits (NEON), `Z`/`P` (SVE, largura variável) | `v0`…`v31` (RVV, `VLEN` variável) |
| Controle/estado | `MXCSR`, palavra de controle/status x87 | `FPCR`, `FPSR` | `fcsr` (`frm` + `fflags`) |

Escrita escalar em registrador vetorial:
- SSE legado preserva os bits altos do XMM; VEX (AVX) zera até o bit máximo.
- AArch64 escalar zera o restante do `Vn`.
- RISC-V: valores `f32` em registrador de 64 bits usam **NaN-boxing** (bits altos todos 1);
  um `f32` lido de um registrador mal "boxado" vira NaN canônico.

### 2.5 Registradores de sistema e especiais — P2

- x86: segmentos (`FS`/`GS` base são essenciais mesmo em modo usuário: TLS), `CR0`–`CR4`, MSRs, `DR0`–`DR7`.
- AArch64: `TPIDR_EL0` (TLS, P1), `NZCV`, `DAIF`, `SCTLR_ELx`, `TTBRx`, `CNTVCT_EL0`…
- RISC-V: CSRs (`cycle`, `time`, `instret` em modo usuário; `mstatus`, `satp`… em modo sistema).

**Implicação:** a IR precisa de leitura/escrita de **registrador de sistema** por ID,
com fallback para helper quando houver efeito colateral (ex.: escrever `satp` invalida TLB).

### 2.6 Bancos de registradores por modo — P3

ARM32 tem registradores "banked" por modo (FIQ, IRQ…); AArch64 tem `SP_ELx` e
`ELR_ELx` por nível de exceção. Só importa em modo sistema.

---

## 3. Tipos de dados

| Tipo | Uso | Suporte em CLIF |
|---|---|---|
| `i1`/bool | Resultado de comparação, flags | Não há `i1`: usar `i8` |
| `i8`, `i16`, `i32`, `i64` | Inteiros | Sim |
| `i128` | `MUL` com resultado 128, `CMPXCHG16B`, pares de registradores | Sim (parcial em alguns backends) |
| `f16`, `bf16` | ARMv8.2 FP16, AVX-512 FP16, Zfh | Suporte limitado; pode exigir helper |
| `f32`, `f64` | FP padrão | Sim |
| `f80` | x87 precisão estendida | **Não**: exige soft-float (P2) |
| `v128` (`i8x16`, `i32x4`, `f64x2`…) | SSE, NEON | Sim |
| `v256`, `v512` | AVX, AVX-512 | **Não**: decompor em 2×/4× `v128` |
| Vetor de largura variável | SVE, RVV | **Não**: fixar `VLEN` em tempo de tradução |

**Implicação:** a IR deve ter seu próprio sistema de tipos, incluindo `f80` e
vetores largos. O backend é que decide como baixá-los (instrução nativa,
decomposição ou helper).

---

## 4. Operações inteiras

### 4.1 Aritmética e lógica básica — P0

`add`, `sub`, `neg`, `and`, `or`, `xor`, `not`, `andn`, comparações com e sem
sinal, `select`/`cmov`, `zext`, `sext`, `trunc`.

Variantes com carry/borrow: `ADC`/`SBB` (x86), `ADC`/`SBC` (ARM). RISC-V não tem.
CLIF tem `iadd_carry`, `isub_borrow`, `uadd_overflow`, `sadd_overflow`.

### 4.2 Shifts e rotações — P0

As regras de **máscara da contagem** divergem:

| | Contagem usada | Contagem 0 |
|---|---|---|
| x86 | `& 31` (32 bits) / `& 63` (64 bits); 8/16 bits usam `& 31` também | **Flags não mudam** |
| AArch64 | `mod largura` | — |
| RV64 | 6 bits baixos (`SLL`), 5 bits (`SLLW`) | — |
| CLIF `ishl`/`ushr`/`sshr` | `mod largura do tipo` | — |

x86 `SHL r8, 9` usa contagem 9 (não `9 mod 8`) → resultado 0; CLIF faria shift de 1.
O lifter precisa mascarar explicitamente quando a regra não coincide com a de CLIF.

Rotações com carry (`RCL`/`RCR`), double shifts (`SHLD`/`SHRD`), `EXTR` (ARM)
e campos de bits (`BFI`, `UBFX`, `SBFX`, `BFXIL`) são P1/P2.

### 4.3 Multiplicação e divisão — P0/P1

| Caso | x86-64 | AArch64 | RV64 |
|---|---|---|---|
| Mul parte alta | `MUL`/`IMUL` 1 operando → `RDX:RAX` | `UMULH`/`SMULH` | `MULH`/`MULHU`/`MULHSU` |
| Div por zero | **Exceção `#DE`** | Resultado **0** | Quociente **todos 1s**, resto = dividendo |
| `INT_MIN / -1` | **Exceção `#DE`** | `INT_MIN` | Quociente `INT_MIN`, resto 0 |
| Div 128/64 | `DIV` usa `RDX:RAX` | Não | Não |

**CLIF `sdiv`/`udiv` geram trap** em divisão por zero e em `INT_MIN/-1`. Para ARM
e RISC-V, o lifter precisa emitir a checagem e o `select` com o resultado
definido pela arquitetura. Para x86, a IR emite uma exceção guest precisa, não
um trap do host.

### 4.4 Manipulação de bits — P1

`clz`, `ctz`, `popcnt`, `bswap`, `bitrev` (ARM `RBIT`), `BSF`/`BSR` (x86: resultado
**indefinido** se a entrada for 0, ZF=1), `LZCNT`/`TZCNT`, BMI1/BMI2 (`PDEP`/`PEXT`
precisam de helper), Zba/Zbb/Zbs (RISC-V). Variantes CRC32 e AES/SHA → helper.

### 4.5 Comportamento indefinido do guest — P1

Algumas instruções têm resultados "indefinidos" na especificação (ex.: flags de
`MUL` em x86, `BSF` com 0). Precisamos escolher **um** comportamento fixo e
documentá-lo, de preferência o mesmo do hardware mais comum (Intel ou AMD), para
ser determinístico.

---

## 5. Flags e códigos de condição

### 5.1 Modelos por arquitetura — P0 (ARM/x86), N/A (RISC-V)

| | Flags | Quem escreve |
|---|---|---|
| x86 | `CF`, `PF`, `AF`, `ZF`, `SF`, `OF`, `DF` (+ `IF`, `TF`…) | Quase toda instrução aritmética/lógica, com regras diferentes por instrução |
| AArch64 | `N`, `Z`, `C`, `V` | Só variantes com `S` (`ADDS`, `SUBS`, `ANDS`, `CMP`…) |
| RISC-V | Nenhuma | — comparações produzem valores (`SLT`) ou estão no branch (`BEQ`) |
| PowerPC (P3) | `CR0`–`CR7`, `XER` (`SO`, `OV`, `CA`) | Instruções com `.` e `o` |

**Diferença crítica:** em subtração, `C` do ARM = **não houve borrow**, e `CF` do
x86 = **houve borrow**. Os valores são invertidos.

Casos especiais de x86: `INC`/`DEC` não alteram `CF`; shifts com contagem 0 não
alteram nada; lógicas zeram `CF`/`OF`; `AF` (carry do bit 3) e `PF` (paridade do
byte baixo) raramente são lidos, mas precisam estar corretos quando forem.

### 5.2 Estratégia: flags preguiçosas — P1

Calcular todas as flags a cada instrução é caro. Estratégia padrão (QEMU, Rosetta, Box64):

1. Guardar `(op, operando_a, operando_b, resultado, largura)` da última instrução que define flags.
2. Calcular uma flag específica só quando ela for lida (`JZ` precisa só de `ZF`).
3. **Análise de vivacidade** no bloco: se as flags são sobrescritas antes de serem lidas, não emitir nada.
4. Fusão `CMP + Jcc` → um único `icmp` + `brif` em CLIF.

**Implicação:** a IR deve ter operações de flag de alto nível, e não só bits
soltos. Ex.: `set_flags(kind=Sub, a, b, res, width)` e `cond(Cond::SignedLess)`.
Uma passada de otimização na IR resolve quais flags precisam ser materializadas.

### 5.3 Condições — P0

x86 tem 16 condições (`O`, `NO`, `B`, `AE`, `E`, `NE`, `BE`, `A`, `S`, `NS`, `P`,
`NP`, `L`, `GE`, `LE`, `G`); ARM tem 16 (`EQ`…`AL`, `NV`). Uma enum `Cond` comum
na IR, definida em termos das flags, cobre ambos.

---

## 6. Memória

### 6.1 Acessos básicos — P0

- Tamanhos: 1, 2, 4, 8, 16 bytes (32/64 para AVX).
- Extensão no load: zero ou sinal (`LB` vs `LBU`, `LDRSB` vs `LDRB`).
- Modos de endereçamento são **resolvidos pelo lifter** em aritmética explícita
  (base + índice×escala + deslocamento, pré/pós-incremento do ARM).
- x86: operandos de memória em instruções aritméticas (`ADD [mem], reg`) viram
  load + op + store na IR.

### 6.2 Endianness — P0 (LE), P3 (BE)

x86, ARM64 (no uso comum) e RISC-V são little-endian. PowerPC, MIPS BE, s390x e
SPARC são big-endian. CLIF tem flag de endianness em `MemFlags`. A IR deve
marcar a ordem de bytes em cada acesso para não fixar LE.

### 6.3 Alinhamento — P1

x86 aceita desalinhado (exceto algumas instruções SSE `MOVAPS` e `CMPXCHG16B`).
AArch64 aceita na maioria dos casos, mas atômicos exigem alinhamento. RISC-V
pode gerar trap ou emular. A IR deve carregar a **garantia de alinhamento** do
acesso para que o backend escolha a instrução certa e gere falha quando o guest exigir.

### 6.4 Tradução de endereço guest → host — P0/P2

| Estratégia | Fase | Custo |
|---|---|---|
| Identidade / base + offset (um `mmap` grande) | P0 | 1 add por acesso |
| Base + offset com guarda (região reservada, falha via SIGSEGV) | P1 | ~0 |
| Tabela de páginas do guest (soft-MMU com TLB) | P2 (modo sistema) | Lookup por acesso |

**Implicação:** a IR opera com **endereços guest**. A tradução é responsabilidade
do backend/runtime, para que possamos trocar de estratégia sem tocar nos lifters.

### 6.5 Instruções de string e repetição — P2

x86 `REP MOVSB/STOSB/CMPSB/SCASB`: loops implícitos dependentes de `RCX` e `DF`,
interrompíveis por exceções no meio (o estado deve refletir o progresso parcial).
Melhor tratar como helper ou como loop explícito na IR.

### 6.6 MMIO — P2

Em modo sistema, acessos a endereços de dispositivo precisam chamar código de
emulação de hardware, não ler memória. Isso cai naturalmente na soft-MMU.

---

## 7. Controle de fluxo

### 7.1 Tipos de salto — P0

| Tipo | Exemplo | Tratamento |
|---|---|---|
| Direto incondicional | `JMP rel`, `B`, `JAL` | Alvo conhecido → encadear blocos |
| Direto condicional | `Jcc`, `B.cond`, `BEQ` | Dois alvos conhecidos |
| Indireto | `JMP reg`, `BR`, `JALR` | Lookup no cache de tradução em runtime |
| Chamada | `CALL`, `BL`, `JAL ra` | Salto + escrita do endereço de retorno |
| Retorno | `RET` | Indireto; pode usar pilha de retorno para prever |
| Compare-and-branch | `CBZ`, `TBZ`, `BEQ` | Condição embutida, sem flags |

**Implicação:** a IR distingue `Jump(const)`, `Branch(cond, t, f)`,
`JumpIndirect(value)`, com **dicas** `Call`/`Return` (para otimizar com uma pilha
de retorno sombra), e `Exit(motivo)`.

### 7.2 Blocos de tradução — P0

- Um bloco começa em um endereço guest e termina na primeira instrução de
  controle de fluxo, em um limite de página ou num limite de tamanho.
- Encadeamento direto (block chaining) entre blocos com alvo fixo: P1.
- Superblocos / traces (seguir saltos para formar regiões maiores): P2.

### 7.3 Casos especiais — P3

- **Delay slots** (MIPS, SPARC): a instrução após o salto executa antes do salto.
- **Execução condicional** (ARM32: quase toda instrução tem condição; Thumb `IT` blocks).
- **Interworking ARM/Thumb**: o bit 0 do alvo troca o conjunto de instruções.
- **x86 `LOOP`/`JECXZ`**: salto condicionado a registrador.

---

## 8. Exceções, traps e interrupções

### 8.1 Fontes de exceção síncrona — P0/P1

| Fonte | Exemplos |
|---|---|
| Instrução inválida / não implementada | `UD2`, opcode desconhecido |
| Falha de memória | Página não mapeada, proteção, desalinhamento |
| Aritmética | x86 `#DE`, FP com exceções desmascaradas |
| Chamada de sistema | `SYSCALL`, `SVC`, `ECALL` |
| Breakpoint / debug | `INT3`, `BRK`, `EBREAK` |
| Instrução privilegiada em modo usuário | `HLT`, `MSR`, `CSRW` |

### 8.2 Exceções precisas — P1

Quando uma instrução falha no meio de um bloco, o estado guest precisa refletir
**exatamente** as instruções anteriores, e o PC deve apontar para a que falhou.
Duas abordagens:

1. **Escrever registradores de volta antes de cada operação que pode falhar.** Simples, mais lento.
2. **Tabela de recuperação** (como o QEMU): mapear offsets do código host →
   PC guest e reconstruir o estado no handler de sinal. Rápido, mais complexo.

**Implicação:** a IR precisa marcar **quais operações podem falhar** e em qual
instrução guest elas estão, para que o backend gere os pontos de sincronização.

### 8.3 Interrupções assíncronas — P2

Em modo sistema, timers e dispositivos geram interrupções. O padrão é checar
uma flag de "interrupção pendente" **no início de cada bloco** (ou nos saltos de
volta, para loops longos) e sair para o dispatcher.

Em modo usuário, o equivalente são **sinais POSIX** entregues ao guest.

---

## 9. Ponto flutuante

### 9.1 Operações — P1

`fadd`, `fsub`, `fmul`, `fdiv`, `fsqrt`, `fma`, `fmin`/`fmax`, `fabs`, `fneg`,
`fcopysign`, comparações (ordenadas/não ordenadas), conversões int↔float,
float↔float, arredondamento para inteiro (`floor`, `ceil`, `trunc`, `nearest`).

### 9.2 Divergências que importam

| Comportamento | x86 SSE | AArch64 | RISC-V | CLIF |
|---|---|---|---|---|
| NaN gerado | `0xFFC00000` (negativo, "QNaN indefinite") | Propaga NaN de entrada; `0x7FC00000` se `FPCR.DN` | Sempre canônico `0x7FC00000` | Não especificado |
| Float → int fora da faixa | `0x80000000` ("integer indefinite") | Satura | Satura (NaN → máximo) | `fcvt_to_sint` (trap) ou `_sat` |
| `min`/`max` com NaN ou ±0 | `MINSS`: retorna o 2º operando | IEEE / `FMINNM` | IEEE 754-2019 `minimumNumber` | `fmin`/`fmax` próprios |
| Denormais | `FTZ`/`DAZ` em `MXCSR` | `FPCR.FZ` | Sempre IEEE | Depende do host |

**Implicação:** o lifter precisa emitir correções explícitas (ex.: `select` para
o "integer indefinite" do x86), e não pode confiar no comportamento de CLIF ou do host.

### 9.3 Modo de arredondamento — P1/P2

- x86: dinâmico em `MXCSR`; AArch64: dinâmico em `FPCR`; RISC-V: dinâmico em `frm` **ou estático por instrução**.
- **CLIF não tem controle de modo de arredondamento** para operações aritméticas.

Opções: (a) assumir round-to-nearest e falhar/avisar caso contrário (MVP);
(b) trocar o modo do host via helper ao entrar/sair do código traduzido;
(c) soft-float.

### 9.4 Flags de exceção FP — P2

`MXCSR`, `FPSR`, `fflags` acumulam `inexact`, `underflow`, `overflow`,
`div-by-zero`, `invalid`. CLIF não expõe isso. Precisamos de helper, de leitura
do estado FP do host, ou de soft-float quando o guest realmente lê essas flags (raro).

### 9.5 x87 — P2

Pilha de 8 registradores de 80 bits, com tag word e ponteiro de topo. Precisão
estendida exige **soft-float** (ex.: crate `softfloat`/`rustc_apfloat`) ou
aceitar a perda de precisão em `f64` (o que muitos emuladores fazem por padrão).

---

## 10. SIMD / vetores

### 10.1 Escopo — P2

- **SSE até SSE4.2 e NEON:** 128 bits, mapeiam bem nos tipos vetoriais de CLIF.
- **AVX/AVX2:** 256 bits → decompor em 2× 128.
- **AVX-512:** 512 bits + registradores de máscara → decompor; considerar não suportar inicialmente.
- **SVE/RVV:** largura variável → fixar `VLEN` em tempo de tradução (ex.: 128).

### 10.2 Operações difíceis

Shuffles arbitrários (`PSHUFB`, `TBL`), operações horizontais, saturadas
(`PADDUSB`, `UQADD`), `PMOVMSKB`, operações de string (`PCMPISTRI`), crypto
(`AESENC`, `SHA256`). Muitas não têm equivalente direto em CLIF e precisam de
uma sequência de instruções ou de helper.

**Implicação:** a IR precisa de um conjunto de operações vetoriais de nível
razoavelmente alto (lane-wise, shuffle, reduce, saturate), em vez de imitar cada
instrução de cada ISA.

---

## 11. Atômicos e modelo de memória

### 11.1 Primitivas — P1

| | x86-64 | AArch64 | RISC-V |
|---|---|---|---|
| CAS | `LOCK CMPXCHG`, `CMPXCHG16B` | `CAS` (LSE) ou `LDXR`/`STXR` | `LR`/`SC` (A), `AMOCAS` (Zacas) |
| RMW | `LOCK ADD/XADD/AND/…`, `XCHG` | `LDADD`, `SWP`… (LSE) | `AMOADD`, `AMOSWAP`… |
| Barreiras | `MFENCE`, `LFENCE`, `SFENCE` | `DMB`, `DSB`, `ISB`, `LDAR`/`STLR` | `FENCE`, `.aq`/`.rl` |

CLIF tem `atomic_load`, `atomic_store`, `atomic_rmw`, `atomic_cas` e `fence`.

### 11.2 LL/SC → CAS — P1

`LDXR`/`STXR` e `LR`/`SC` não existem em CLIF. Tradução usual: emular com CAS
(`SC` sucede se o valor ainda for o mesmo lido pelo `LR`). Isso tem o **problema
ABA**, aceito pela maioria dos emuladores. A IR deve ter `load_reserved`/
`store_conditional` como operações próprias, para que o backend decida.

### 11.3 Modelo de memória — P1/P2

- x86 é **TSO** (forte); ARM e RISC-V são **fracos** (RVWMO).
- **Guest fraco → host forte** (ARM → x86): seguro, as barreiras viram no-op ou `mfence`.
- **Guest forte → host fraco** (x86 → ARM): cada load/store precisa de semântica
  acquire/release ou de barreiras. Isso custa caro. Alternativas: modo TSO do
  hardware (Apple Silicon), ou heurísticas (só em memória compartilhada).

**Implicação:** a IR deve declarar a **ordenação** de cada acesso
(`relaxed`, `acquire`, `release`, `seq_cst`) e o modelo do guest, deixando o
backend inserir as barreiras certas para o host.

### 11.4 Multithread no guest — P1

Guests com várias threads exigem: estado de CPU por thread, cache de tradução
compartilhado e thread-safe, e atômicos corretos. É uma decisão de arquitetura
do runtime, que deve ser tomada cedo.

---

## 12. Modos de execução e privilégio

| Arch | Modos | Relevância |
|---|---|---|
| x86 | Real (16), protegido (32), longo (64), compatibilidade, SMM; anéis 0–3 | Modo usuário: só 64 (e talvez 32). Sistema: todos |
| ARM | AArch64 / AArch32 (ARM + Thumb); EL0–EL3 | Modo usuário: EL0 AArch64 |
| RISC-V | M, S, U (+ H) | Modo usuário: U |

**Implicação:** o modo atual afeta a **decodificação** (x86 16/32/64, ARM/Thumb)
e a **semântica** (largura padrão de operandos e endereços). O cache de tradução
deve ser indexado por `(pc, modo)`, não só por `pc`.

---

## 13. Instruções de sistema e diversas

| Categoria | Exemplos | Tratamento sugerido | Prioridade |
|---|---|---|---|
| Identificação | `CPUID`, `MRS MIDR_EL1`, `misa` | Helper que retorna as features **emuladas** | P1 |
| Tempo/contadores | `RDTSC`, `CNTVCT_EL0`, `rdcycle`, `rdtime`, `rdinstret` | Helper (relógio do host) | P1 |
| Hints | `NOP`, `PAUSE`, `YIELD`, `PREFETCH` | No-op | P0 |
| Espera | `HLT`, `WFI`, `WFE` | Sair para o runtime | P2 |
| Cache | `CLFLUSH`, `DC CIVAC`, `IC IVAU`, `FENCE.I` | No-op ou invalidar cache de tradução | P1 |
| TLB / MMU | `INVLPG`, `TLBI`, `SFENCE.VMA` | Invalidar soft-TLB | P2 |
| Números aleatórios | `RDRAND`, `RNDR`, Zkr | Helper | P2 |
| TLS | `FS`/`GS` base, `TPIDR_EL0`, `tp` | Campo no estado da CPU | P1 |

**Implicação:** a IR precisa de uma operação genérica `call_helper(id, args) -> ret`
com uma descrição de efeitos colaterais (lê estado? escreve estado? pode gerar exceção?).

---

## 14. Código auto-modificável e cache de tradução

- x86 garante coerência entre escrita de código e execução **sem** instrução
  explícita. É preciso detectar escritas em páginas já traduzidas.
- ARM e RISC-V exigem manutenção explícita (`IC IVAU` + `ISB`, `FENCE.I`). Podemos
  usar esse sinal para invalidar.
- Técnica usual: proteger como somente leitura as páginas guest que contêm
  código traduzido; na falha de escrita, invalidar os blocos daquela página.
- JITs dentro do guest (JavaScript, Java) exercitam muito esse caminho.
- **Instrução que cruza limite de página:** o bloco depende de duas páginas.

---

## 15. Modo usuário: syscalls e ABI

Se o primeiro alvo for **modo usuário** (como `qemu-user`, Box64, Rosetta):

- **Loader ELF** (P0): mapear segmentos, montar pilha inicial (`argc`, `argv`, `envp`, `auxv`).
- **Tradução de syscalls** (P0/P1): números diferentes por arch, structs com
  layout diferente (`stat`, `sigaction`), ponteiros guest → host.
- **Sinais** (P1): entregar sinais do host ao guest, montar o frame de sinal do guest.
- **Threads** (`clone`) (P1), **`mmap`/`brk`** (P0), **`vDSO`** (P2).
- Bibliotecas: rodar a libc do guest (mais simples) ou fazer *thunking* para a
  libc do host (mais rápido, muito mais complexo; P3).

Em **modo sistema**, nada disso existe; em vez disso, precisamos emular
dispositivos, MMU, interrupções e firmware.

---

## 16. Requisitos do decoder

| Requisito | Detalhe | Prioridade |
|---|---|---|
| Interface pura | `decode(bytes, addr, modo) -> Result<(Inst, len), DecodeError>` | P0 |
| Tamanho variável | x86: 1–15 bytes; RISC-V: 2 (C) ou 4; ARM64: sempre 4; Thumb: 2 ou 4 | P0 |
| Erros distintos | Opcode inválido vs bytes insuficientes (fim de página / buffer) | P0 |
| Dependência de modo | x86 16/32/64; ARM/Thumb; extensões RISC-V habilitadas | P1 |
| Extensões configuráveis | Recusar instruções de extensões não emuladas (ex.: sem `V`) | P1 |
| Disassembler | `Display` para `Inst`, comparável ao `objdump` | P0 |
| Testes | Comparar com `objdump`/`llvm-mc` em massa; fuzzing | P0 |
| Desempenho | Não é crítico: cada bloco é decodificado uma vez e depois fica em cache | — |

---

## 17. Proposta inicial de construções da IR

Esboço para discussão. Os nomes são provisórios.

> **Implementado em `crates/opencpu-ir`** (primeira versão, só inteiros). O que
> mudou em relação ao esboço abaixo:
>
> - **SSA por bloco**, não por instrução guest: valores podem ser usados por
>   instruções seguintes do mesmo bloco.
> - **Bloco sem fluxo de controle interno**: resultados condicionais usam
>   `select`; exceções condicionais, `trap_if`.
> - **`WriteReg` sem política** (`zext`/`sext`/`merge`): escreve só os bytes do
>   valor no offset dado. Zerar ou estender o resto do registrador é feito pelo
>   lifter com conversões antes de uma escrita de largura total.
> - **Tipo `bool`** explícito para comparações e condições.
> - **Divisão com pré-condição**: divisor zero e `MIN / -1` devem ser excluídos
>   pelo lifter (cada guest define esses casos de um jeito).
> - **Shifts e rotações** usam a quantidade módulo a largura, como Wasm e Cranelift.
> - **`Exit`** substitui `Syscall`/`Halt`, com o motivo (`syscall`,
>   `breakpoint`, `sync_icache`) e os endereços `pc`/`next_pc`.
> - **Ainda não implementados**: ponto flutuante, vetores, flags, atômicos,
>   LR/SC e `CallHelper`. Entram quando um guest precisar.

### 17.1 Estrutura

```
Block {
    guest_start: u64,
    mode: ExecMode,
    insts: Vec<GuestInst>,       // uma entrada por instrução guest
    exit: Terminator,
}

GuestInst {
    addr: u64,
    len: u8,
    ops: Vec<Op>,                // operações da IR desta instrução
}
```

Manter o agrupamento por instrução guest dá, de graça, o mapeamento necessário
para exceções precisas e para debug.

### 17.2 Valores e tipos

- Valores temporários numerados (`t0`, `t1`…), atribuídos uma vez **dentro de uma instrução guest**.
- Tipos: `I8`, `I16`, `I32`, `I64`, `I128`, `F32`, `F64`, `F80`, `V128`, `V256`, `V512`.

### 17.3 Operações (categorias)

| Categoria | Operações |
|---|---|
| Estado | `ReadReg{reg, ty, offset}`, `WriteReg{reg, value, policy: Zext\|Sext\|Merge}`, `ReadSysReg`, `WriteSysReg` |
| Constantes | `Const{ty, value}`, `GuestPc` |
| Inteiro | `Add`, `Sub`, `Mul`, `MulHi{signed}`, `Div{signed}`, `Rem{signed}`, `And`, `Or`, `Xor`, `Not`, `Shl`, `Shr{signed}`, `Rotl`, `Rotr`, `Clz`, `Ctz`, `Popcnt`, `Bswap`, `Zext`, `Sext`, `Trunc`, `Cmp{cond}`, `Select` |
| Flags | `SetFlags{kind, a, b, result, width}`, `GetFlag{flag}`, `EvalCond{cond}` |
| Memória | `Load{ty, addr, ext, endian, align, order}`, `Store{…}`, `LoadReserved`, `StoreConditional`, `AtomicRmw{op}`, `AtomicCas`, `Fence{kind}` |
| FP | `FAdd`, `FSub`, `FMul`, `FDiv`, `FSqrt`, `FMa`, `FMin`/`FMax{semantics}`, `FCmp`, `FCvt{from, to, rounding, saturate}`, `FRound{mode}` |
| Vetor | Lane-wise genéricas, `Shuffle`, `Splat`, `ExtractLane`, `InsertLane`, `Reduce`, `SatAdd`/`SatSub` |
| Exceções | `TrapIf{cond, kind}`, `Raise{kind}` |
| Helpers | `CallHelper{id, args, effects}` |

### 17.4 Terminadores

```
Terminator =
    Jump(u64)
  | Branch { cond, taken: u64, not_taken: u64 }
  | JumpIndirect { target, hint: None | Call | Return }
  | Syscall { next_pc }
  | Exception { kind }
  | Halt
```

### 17.5 Princípios

1. **Sem SSA global na IR**: SSA é construído no backend (o `FunctionBuilder` do Cranelift faz isso).
2. **Semântica completa e explícita**: o lifter já emitiu máscaras de shift,
   checagens de divisão e correções de FP. O backend não "adivinha" regras do guest.
3. **Neutra em relação ao host**: endereços são guest; tradução de memória e
   barreiras ficam a cargo do backend/runtime.
4. **Otimizável**: eliminação de flags mortas, propagação de constantes e
   eliminação de leituras/escritas redundantes de registradores rodam na IR,
   antes do CLIF.

---

## 18. Escopo do MVP

Objetivo: executar um binário **RV64I estático, modo usuário, Linux**, na arch
do host, via Cranelift.

- [ ] Decoder RV64I (+ disassembler + testes contra `objdump`)
- [ ] IR: registradores, constantes, inteiros, load/store, terminadores
- [ ] Lifter RV64I → IR
- [ ] Backend Cranelift (JIT) com `CpuState` e `x0` resolvido no lifter
- [ ] Runtime: dispatcher + cache de blocos `pc → fn`
- [ ] Memória guest: base + offset em um `mmap`
- [ ] Loader ELF estático
- [ ] Syscalls mínimas: `write`, `exit`, `exit_group`, `brk`, `mmap`
- [ ] Teste de ponta a ponta: "hello world" compilado com `riscv64-linux-gnu-gcc -static`

Próximos incrementos: M (mul/div), A (atômicos), C (compactas), F/D (FP) →
RV64GC completo → AArch64 → x86-64.

---

## 19. Questões em aberto

1. **Modo usuário, modo sistema ou ambos?** Muda o runtime inteiro (syscalls vs dispositivos/MMU).
2. **Quais hosts?** Só x86-64 e AArch64 (backends Cranelift), ou também Wasm (backend próprio)?
3. **Fidelidade de FP:** exata (soft-float onde necessário) ou "rápida" (host + correções principais)?
4. **Guests big-endian** entram no escopo?
5. **Multithread no guest** desde o início ou depois?
6. **Granularidade da IR para SIMD:** ops genéricas vs ops espelhando instruções específicas?
7. **Exceções precisas:** escrita antecipada de registradores (simples) ou tabela de recuperação (rápida)?
8. **Interpretador da IR** como segundo backend para testes e validação do Cranelift?
