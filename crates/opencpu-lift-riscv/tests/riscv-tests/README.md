# riscv-tests

Executables built from the official [riscv-tests](https://github.com/riscv-software-src/riscv-tests)
ISA suites that OpenCPU supports: `rv64ui` (base integer, including
`fence_i` and misaligned data) and `rv64uc` (compressed instructions).

They are built for Linux user mode with `env/riscv_test.h`, OpenCPU's own
test environment, in place of riscv-test-env's machine-mode one: a test
exits with status 0 when it passes, or with the number of the failing case.

`build.sh` rebuilds them from the pinned riscv-tests commit. The tests are
distributed under the riscv-tests license, in `LICENSE`.
