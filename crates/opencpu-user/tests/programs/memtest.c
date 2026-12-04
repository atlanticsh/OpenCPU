// Memory: lazy reservations, page permissions, mprotect, mremap, shared
// and private mappings across fork, file mappings, msync, madvise,
// /proc/self/maps and code written at run time. Prints one line per check;
// the expected output comes from qemu-riscv64.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define PAGE 4096
#define FILE_PATH "/tmp/memtest.dat"

// Runs f(arg) in a child; returns the signal that killed it, or 0.
static int crash_signal(void (*f)(volatile char *), volatile char *arg) {
    pid_t pid = fork();
    if (pid == 0) {
        f(arg);
        _exit(0);
    }
    int status;
    waitpid(pid, &status, 0);
    return WIFSIGNALED(status) ? WTERMSIG(status) : 0;
}

static void do_read(volatile char *p) { (void)*p; }
static void do_write(volatile char *p) { *p = 1; }
static void do_call(volatile char *p) { ((void (*)(void))p)(); }

static const char *err(long r) {
    return r == -1 ? strerror(errno) : "ok";
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);

    // A large reservation costs nothing until touched.
    size_t huge = (size_t)8 << 30;
    char *res = mmap(NULL, huge, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    printf("reserve 8 GiB: %s\n", res == MAP_FAILED ? "failed" : "ok");
    printf("reserved page reads: signal %d\n", crash_signal(do_read, res + huge / 2));
    char *piece = res + ((size_t)3 << 30);
    printf("mprotect piece: %s\n", err(mprotect(piece, 1 << 20, PROT_READ | PROT_WRITE)));
    piece[0] = 'a';
    piece[(1 << 20) - 1] = 'z';
    printf("piece: %c%c, next page: signal %d\n", piece[0], piece[(1 << 20) - 1],
           crash_signal(do_read, piece + (1 << 20)));
    munmap(res, huge);

    // 1 GiB of zeroes, touched sparsely.
    size_t big = (size_t)1 << 30;
    unsigned char *z = mmap(NULL, big, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    unsigned sum = 0;
    for (size_t i = 0; i < big; i += 64 << 20) {
        sum += z[i];
        z[i] = (unsigned char)(i >> 26);
    }
    for (size_t i = 0; i < big; i += 64 << 20) sum += z[i];
    printf("1 GiB sparse: sum %u\n", sum);
    munmap(z, big);

    // Permissions.
    char *p = mmap(NULL, 3 * PAGE, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    printf("write read-only: signal %d\n", crash_signal(do_write, p));
    printf("execute data: signal %d\n", crash_signal(do_call, p));
    mprotect(p + PAGE, PAGE, PROT_NONE);
    printf("read PROT_NONE: signal %d, neighbor reads: %d\n",
           crash_signal(do_read, p + PAGE), crash_signal(do_read, p + 2 * PAGE));
    mprotect(p, 3 * PAGE, PROT_READ | PROT_WRITE);
    p[PAGE] = 7;
    printf("after mprotect rw: %d\n", p[PAGE]);
    printf("mprotect unmapped: %s\n", err(mprotect(p + 3 * PAGE + (64 << 20), PAGE, PROT_READ)));
    printf("mmap length 0: %s\n", err((long)mmap(NULL, 0, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0)));
    void *again = mmap(p, PAGE, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE, -1, 0);
    printf("MAP_FIXED_NOREPLACE over a mapping: %s\n", err((long)again));
    // A hole in the middle.
    munmap(p + PAGE, PAGE);
    printf("hole: signal %d, ends: %d %d\n", crash_signal(do_read, p + PAGE),
           crash_signal(do_write, p), crash_signal(do_write, p + 2 * PAGE));
    munmap(p, 3 * PAGE);

    // mremap: in place, moving, fixed.
    char *r = mmap(NULL, 2 * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    strcpy(r, "remap me");
    char *block = mmap(r + 2 * PAGE, PAGE, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0);
    void *grown = mremap(r, 2 * PAGE, 4 * PAGE, 0);
    printf("grow blocked in place: %s\n", err((long)grown));
    char *moved = mremap(r, 2 * PAGE, 16 * PAGE, MREMAP_MAYMOVE);
    printf("grow by moving: %s, moved %d, kept \"%s\", old: signal %d\n", err((long)moved),
           moved != r, moved, crash_signal(do_read, r));
    moved[15 * PAGE] = 1;
    char *shrunk = mremap(moved, 16 * PAGE, PAGE, 0);
    printf("shrink: same %d, tail: signal %d\n", shrunk == moved, crash_signal(do_read, moved + PAGE));
    char *target = mmap(NULL, 8 * PAGE, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    char *fixed = mremap(shrunk, PAGE, 2 * PAGE, MREMAP_MAYMOVE | MREMAP_FIXED, target + 4 * PAGE);
    printf("fixed: at target %d, kept \"%s\"\n", fixed == target + 4 * PAGE, fixed);
    munmap(block, PAGE);
    munmap(target, 8 * PAGE);

    // Private memory is copied on fork; shared memory is not.
    int *priv = mmap(NULL, PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    int *shared = mmap(NULL, PAGE, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    *priv = 1;
    *shared = 1;
    pid_t pid = fork();
    if (pid == 0) {
        *priv = 2;
        *shared = 2;
        _exit(0);
    }
    waitpid(pid, NULL, 0);
    printf("after child writes: private %d, shared %d\n", *priv, *shared);

    // Files.
    int fd = open(FILE_PATH, O_RDWR | O_CREAT | O_TRUNC, 0644);
    char text[PAGE + 100];
    for (size_t i = 0; i < sizeof text; i++) text[i] = 'a' + i % 26;
    write(fd, text, sizeof text);
    char *fp = mmap(NULL, 2 * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
    printf("private file map: %.5s ... %.3s, past end: %d\n", fp, fp + PAGE + 97, fp[PAGE + 100]);
    fp[0] = 'X';
    char check[8] = {0};
    pread(fd, check, 5, 0);
    printf("private write leaves the file: %s, map: %.5s\n", check, fp);
    madvise(fp, PAGE, MADV_DONTNEED);
    printf("madvise DONTNEED rereads the file: %.5s\n", fp);
    munmap(fp, 2 * PAGE);

    char *sp = mmap(NULL, 2 * PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    memcpy(sp + 1, "SHARED", 6);
    sp[PAGE + 150] = '!';  // past the end of the file: not written back
    pid = fork();
    if (pid == 0) {
        sp[PAGE] = '#';
        _exit(0);
    }
    waitpid(pid, NULL, 0);
    printf("msync: %s\n", err(msync(sp, 2 * PAGE, MS_SYNC)));
    memset(check, 0, sizeof check);
    pread(fd, check, 7, 0);
    char at_page[2] = {0};
    pread(fd, at_page, 1, PAGE);
    printf("shared write reaches the file: %s, child's: %s, size %ld\n", check, at_page,
           (long)lseek(fd, 0, SEEK_END));

    // /proc/self/maps shows the mapping with its path.
    FILE *maps = fopen("/proc/self/maps", "r");
    char line[512];
    int file_line = 0, stack_line = 0;
    while (fgets(line, sizeof line, maps)) {
        if (strstr(line, FILE_PATH) && strstr(line, " rw-s ")) file_line = 1;
        if (strstr(line, "[stack]")) stack_line = 1;
    }
    fclose(maps);
    printf("maps: file mapping %d, stack %d\n", file_line, stack_line);
    munmap(sp, 2 * PAGE);
    close(fd);

    // Shared read-write mapping of a read-only descriptor.
    fd = open(FILE_PATH, O_RDONLY);
    void *bad = mmap(NULL, PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    printf("shared writable map of read-only fd: %s\n", err((long)bad));
    close(fd);
    unlink(FILE_PATH);

    // Code written at run time: li a0, N; ret.
    uint32_t *code = mmap(NULL, PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    int results[2];
    for (int n = 0; n < 2; n++) {
        mprotect(code, PAGE, PROT_READ | PROT_WRITE);
        code[0] = 0x00000513 | (uint32_t)(42 + n) << 20;
        code[1] = 0x00008067;
        mprotect(code, PAGE, PROT_READ | PROT_EXEC);
        __builtin___clear_cache((char *)code, (char *)(code + 2));
        results[n] = ((int (*)(void))code)();
    }
    printf("generated code: %d %d\n", results[0], results[1]);

    // Rewritten in place on a writable and executable page, made visible by
    // __riscv_flush_icache (through __builtin___clear_cache) or fence.i.
    uint32_t *rwx = mmap(NULL, PAGE, PROT_READ | PROT_WRITE | PROT_EXEC,
                         MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    int rewritten[3];
    for (int n = 0; n < 3; n++) {
        rwx[0] = 0x00000513 | (uint32_t)(50 + n) << 20;
        rwx[1] = 0x00008067;
        if (n == 2)
            __asm__ volatile("fence.i" ::: "memory");
        else
            __builtin___clear_cache((char *)rwx, (char *)(rwx + 2));
        rewritten[n] = ((int (*)(void))rwx)();
    }
    printf("code rewritten in place: %d %d %d\n", rewritten[0], rewritten[1], rewritten[2]);

    // The heap (musl's sbrk only reports the break: call brk directly).
    char *heap = (char *)syscall(SYS_brk, 0);
    char *end = (char *)syscall(SYS_brk, heap + 3 * PAGE);
    end[-1] = 5;
    printf("brk: grew %ld, last byte %d, beyond: signal %d\n", (long)(end - heap), end[-1],
           crash_signal(do_read, end + 2 * PAGE));
    return 0;
}
