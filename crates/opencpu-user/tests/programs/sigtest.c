// Signals in depth: handlers for faults (SIGSEGV, SIGILL, SIGTRAP) with
// si_addr and si_code, fixing a fault and returning, faults that kill when
// blocked or ignored, sigaltstack (SA_ONSTACK, nesting, stack overflow,
// SS_DISABLE), the siginfo of kill, tkill, sigqueue, SIGCHLD, SIGPIPE
// and timers, queued real-time signals, signalfd's view of them, and a
// spinning thread preempted by SIGURG.
//
// Prints offsets and booleans instead of addresses, so the output does not
// depend on where things are mapped.
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <setjmp.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/signalfd.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <time.h>
#include <ucontext.h>
#include <unistd.h>

static sigjmp_buf jump;
static siginfo_t last;
static char log_buf[64];
static int log_len;

static void handle(int sig, void (*fn)(int, siginfo_t *, void *), int flags) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = fn;
    sa.sa_flags = SA_SIGINFO | flags;
    sigemptyset(&sa.sa_mask);
    sigaction(sig, &sa, NULL);
}

static void record(int sig, siginfo_t *si, void *uc) {
    (void)sig;
    (void)uc;
    memcpy(&last, si, sizeof *si);
}

static void record_and_jump(int sig, siginfo_t *si, void *uc) {
    record(sig, si, uc);
    siglongjmp(jump, 1);
}

static long offset(void *addr, void *base) {
    return (long)((char *)addr - (char *)base);
}

// ---- Faults -------------------------------------------------------------

static char *ro_page;

static void unprotect(int sig, siginfo_t *si, void *uc) {
    record(sig, si, uc);
    mprotect(ro_page, 4096, PROT_READ | PROT_WRITE);
}

extern char ill_at[], brk_at[];

__attribute__((noinline)) static void illegal(void) {
    __asm__ volatile(".globl ill_at\nill_at: .2byte 0" ::: "memory");
}

__attribute__((noinline)) static void breakpoint(void) {
    __asm__ volatile(".globl brk_at\nbrk_at: .4byte 0x00100073" ::: "memory");
}

/// Skips the faulting instruction (`len` bytes) by moving the saved pc.
static int skip_len;
static void skip(int sig, siginfo_t *si, void *ctx) {
    record(sig, si, ctx);
    ucontext_t *uc = ctx;
    uc->uc_mcontext.__gregs[0] += skip_len;
}

static void faults(void) {
    handle(SIGSEGV, record_and_jump, 0);
    if (!sigsetjmp(jump, 1)) *(volatile int *)16 = 1;
    printf("write near null: sig %d code %d addr %ld\n", last.si_signo, last.si_code,
           offset(last.si_addr, 0));
    // The mask was restored by siglongjmp: a second fault is caught too.
    if (!sigsetjmp(jump, 1)) (void)*(volatile int *)0;
    printf("read null: sig %d code %d addr %ld\n", last.si_signo, last.si_code,
           offset(last.si_addr, 0));

    char *two = mmap(NULL, 8192, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    munmap(two + 4096, 4096);
    if (!sigsetjmp(jump, 1)) (void)*(volatile char *)(two + 4096 + 8);
    printf("unmapped page: code %d offset %ld\n", last.si_code, offset(last.si_addr, two));

    mprotect(two, 4096, PROT_NONE);
    if (!sigsetjmp(jump, 1)) (void)*(volatile char *)(two + 24);
    printf("PROT_NONE read: code %d offset %ld\n", last.si_code, offset(last.si_addr, two));

    // A non-executable page: the fetch faults at the page.
    mprotect(two, 4096, PROT_READ | PROT_WRITE);
    two[0] = 0x82;  // c.ret
    two[1] = 0x80;
    if (!sigsetjmp(jump, 1)) ((void (*)(void))two)();
    printf("execute RW page: sig %d code %d offset %ld\n", last.si_signo, last.si_code,
           offset(last.si_addr, two));
    if (!sigsetjmp(jump, 1)) ((void (*)(void))(uintptr_t)0x1000)();
    printf("jump to unmapped: code %d addr %#lx\n", last.si_code, (unsigned long)last.si_addr);
    munmap(two, 4096);

    // Fixing the fault in the handler and returning retries the write.
    ro_page = mmap(NULL, 4096, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    handle(SIGSEGV, unprotect, 0);
    ro_page[100] = 7;
    printf("read-only write: code %d offset %ld, retried: %d\n", last.si_code,
           offset(last.si_addr, ro_page), ro_page[100]);
    munmap(ro_page, 4096);

    handle(SIGILL, skip, 0);
    skip_len = 2;
    illegal();
    printf("illegal instruction: sig %d code %d at label %d\n", last.si_signo, last.si_code,
           last.si_addr == ill_at);
    handle(SIGTRAP, skip, 0);
    skip_len = 4;
    breakpoint();
    printf("ebreak: sig %d code %d at label %d\n", last.si_signo, last.si_code,
           last.si_addr == brk_at);
    signal(SIGSEGV, SIG_DFL);
    signal(SIGILL, SIG_DFL);
    signal(SIGTRAP, SIG_DFL);
}

static void report_child(const char *what, void (*fn)(void)) {
    fflush(stdout);
    pid_t pid = fork();
    if (pid == 0) {
        fn();
        _exit(0);
    }
    int status;
    waitpid(pid, &status, 0);
    if (WIFSIGNALED(status))
        printf("%s: killed by signal %d\n", what, WTERMSIG(status));
    else
        printf("%s: exited %d\n", what, WEXITSTATUS(status));
}

static void null_write(void) { *(volatile int *)0 = 1; }

static void blocked_fault(void) {
    handle(SIGSEGV, record_and_jump, 0);
    sigset_t s;
    sigemptyset(&s);
    sigaddset(&s, SIGSEGV);
    sigprocmask(SIG_BLOCK, &s, NULL);
    null_write();
}

static void ignored_fault(void) {
    signal(SIGSEGV, SIG_IGN);
    null_write();
}

static void fault_again(int sig, siginfo_t *si, void *uc) {
    (void)sig;
    (void)si;
    (void)uc;
    null_write();
}

static void fault_in_handler(void) {
    handle(SIGSEGV, fault_again, 0);
    null_write();
}

static void fault_handled(void) {
    handle(SIGSEGV, record_and_jump, 0);
    if (!sigsetjmp(jump, 1)) null_write();
    _exit(3);
}

#pragma clang diagnostic ignored "-Winfinite-recursion"
static int deep(int n) {
    volatile char pad[256];
    pad[0] = (char)n;
    return deep(n + 1) + pad[0];
}

static char alt[65536];

static int on_alt(void *p) {
    return (char *)p >= alt && (char *)p < alt + sizeof alt;
}

static void overflow_caught(int sig, siginfo_t *si, void *uc) {
    (void)si;
    (void)uc;
    char local;
    _exit(sig == SIGSEGV && on_alt(&local) ? 5 : 6);
}

static void overflow_without_altstack(void) {
    handle(SIGSEGV, overflow_caught, SA_ONSTACK);
    deep(0);
}

static void overflow_with_altstack(void) {
    stack_t ss = {.ss_sp = alt, .ss_size = sizeof alt};
    sigaltstack(&ss, NULL);
    handle(SIGSEGV, overflow_caught, SA_ONSTACK);
    deep(0);
}

static void fatal_faults(void) {
    report_child("fault with SIGSEGV blocked", blocked_fault);
    report_child("fault with SIGSEGV ignored", ignored_fault);
    report_child("fault inside the SIGSEGV handler", fault_in_handler);
    report_child("fault handled", fault_handled);
    report_child("illegal instruction, default action", illegal);
    report_child("stack overflow, no alternate stack", overflow_without_altstack);
    report_child("stack overflow, alternate stack (exit 5 = handled there)",
                 overflow_with_altstack);
}

// ---- sigaltstack ----------------------------------------------------------

static struct {
    int on_alt, flags, eperm, stack_ok, stack_flags, nested_below;
} seen;

static char *outer_local;

static void nested(int sig, siginfo_t *si, void *uc) {
    (void)sig;
    (void)si;
    (void)uc;
    char local;
    seen.nested_below = on_alt(&local) && &local < outer_local;
}

static void altstack_handler(int sig, siginfo_t *si, void *ctx) {
    (void)sig;
    (void)si;
    ucontext_t *uc = ctx;
    char local;
    seen.on_alt = on_alt(&local);
    stack_t now;
    sigaltstack(NULL, &now);
    seen.flags = now.ss_flags;
    stack_t again = {.ss_sp = alt, .ss_size = sizeof alt};
    seen.eperm = sigaltstack(&again, NULL) == -1 && errno == EPERM;
    seen.stack_ok = uc->uc_stack.ss_sp == alt && uc->uc_stack.ss_size == sizeof alt;
    seen.stack_flags = uc->uc_stack.ss_flags;
    outer_local = &local;
    seen.nested_below = -1;
    if (sig == SIGUSR1) raise(SIGUSR2);
}

static void *thread_altstack(void *arg) {
    (void)arg;
    stack_t ss;
    sigaltstack(NULL, &ss);
    return (void *)(intptr_t)ss.ss_flags;
}

static void altstacks(void) {
    stack_t ss;
    sigaltstack(NULL, &ss);
    printf("altstack at start: flags %d size %zu\n", ss.ss_flags, ss.ss_size);

    stack_t small = {.ss_sp = alt, .ss_size = 1000};
    printf("too small: %d %s\n", sigaltstack(&small, NULL), strerror(errno));
    stack_t bad = {.ss_sp = alt, .ss_size = sizeof alt, .ss_flags = 7};
    printf("bad flags: %d %s\n", sigaltstack(&bad, NULL), strerror(errno));

    ss = (stack_t){.ss_sp = alt, .ss_size = sizeof alt};
    printf("set: %d\n", sigaltstack(&ss, NULL));
    sigaltstack(NULL, &ss);
    printf("now: flags %d size %zu same %d\n", ss.ss_flags, ss.ss_size, ss.ss_sp == alt);

    handle(SIGUSR1, altstack_handler, SA_ONSTACK);
    handle(SIGUSR2, nested, SA_ONSTACK);
    raise(SIGUSR1);
    printf("SA_ONSTACK handler: on alt %d, flags %d, EPERM %d, uc_stack ok %d flags %d, "
           "nested below %d\n",
           seen.on_alt, seen.flags, seen.eperm, seen.stack_ok, seen.stack_flags,
           seen.nested_below);

    handle(SIGUSR1, altstack_handler, 0);
    raise(SIGUSR1);
    printf("handler without SA_ONSTACK: on alt %d, flags %d\n", seen.on_alt, seen.flags);
    sigaltstack(NULL, &ss);
    printf("after the handlers: flags %d\n", ss.ss_flags);

    pthread_t t;
    void *flags;
    pthread_create(&t, NULL, thread_altstack, NULL);
    pthread_join(t, &flags);
    printf("new thread's altstack flags: %ld\n", (long)(intptr_t)flags);
    fflush(stdout);
    pid_t pid = fork();
    if (pid == 0) {
        sigaltstack(NULL, &ss);
        _exit(ss.ss_sp == alt && ss.ss_size == sizeof alt && ss.ss_flags == 0 ? 0 : 1);
    }
    int status;
    waitpid(pid, &status, 0);
    printf("fork keeps the altstack: %d\n", WEXITSTATUS(status) == 0);

    ss.ss_flags = SS_DISABLE;
    sigaltstack(&ss, NULL);
    sigaltstack(NULL, &ss);
    handle(SIGUSR1, altstack_handler, SA_ONSTACK);
    raise(SIGUSR1);
    printf("disabled: flags %d size %zu, handler on alt %d\n", ss.ss_flags, ss.ss_size,
           seen.on_alt);

    signal(SIGUSR1, SIG_DFL);
    signal(SIGUSR2, SIG_DFL);
}

// ---- siginfo ------------------------------------------------------------------

static void senders(void) {
    handle(SIGUSR1, record, 0);
    kill(getpid(), SIGUSR1);
    printf("kill: code %d, pid ok %d, uid ok %d\n", last.si_code, last.si_pid == getpid(),
           last.si_uid == getuid());
    raise(SIGUSR1);
    printf("raise (tkill): code %d, pid ok %d\n", last.si_code, last.si_pid == getpid());
    sigqueue(getpid(), SIGUSR1, (union sigval){.sival_int = 42});
    printf("sigqueue: code %d, value %d, pid ok %d\n", last.si_code, last.si_value.sival_int,
           last.si_pid == getpid());

    siginfo_t mine;
    memset(&mine, 0, sizeof mine);
    mine.si_code = -60;
    mine.si_value.sival_int = 7;
    long r = syscall(SYS_rt_sigqueueinfo, getpid(), SIGUSR1, &mine);
    printf("rt_sigqueueinfo to self: %ld, code %d, value %d\n", r, last.si_code,
           last.si_value.sival_int);
    signal(SIGUSR1, SIG_DFL);

    int fds[2];
    pipe(fds);
    close(fds[0]);
    handle(SIGPIPE, record, 0);
    ssize_t n = write(fds[1], "x", 1);
    printf("SIGPIPE: write %zd %s, code %d, pid ok %d\n", n, strerror(errno), last.si_code,
           last.si_pid == getpid());
    close(fds[1]);
    signal(SIGPIPE, SIG_DFL);
}

static void log_signal(int sig, siginfo_t *si, void *uc) {
    (void)uc;
    if (sig == SIGUSR2)
        log_buf[log_len++] = 'U';
    else
        log_buf[log_len++] = (char)('0' + si->si_value.sival_int);
}

static void queued(void) {
    handle(SIGRTMIN, log_signal, 0);
    handle(SIGUSR2, log_signal, 0);
    sigset_t s, old;
    sigemptyset(&s);
    sigaddset(&s, SIGRTMIN);
    sigaddset(&s, SIGUSR2);
    sigprocmask(SIG_BLOCK, &s, &old);
    for (int i = 1; i <= 3; i++) sigqueue(getpid(), SIGRTMIN, (union sigval){.sival_int = i});
    kill(getpid(), SIGUSR2);
    kill(getpid(), SIGUSR2);
    sigset_t pending;
    sigpending(&pending);
    printf("pending: SIGRTMIN %d, SIGUSR2 %d\n", sigismember(&pending, SIGRTMIN),
           sigismember(&pending, SIGUSR2));
    sigprocmask(SIG_SETMASK, &old, NULL);
    log_buf[log_len] = 0;
    printf("delivered after unblocking: %s\n", log_buf);

    // The same through sigtimedwait: one at a time, in order.
    sigprocmask(SIG_BLOCK, &s, NULL);
    for (int i = 4; i <= 6; i++) sigqueue(getpid(), SIGRTMIN, (union sigval){.sival_int = i});
    struct timespec zero = {0, 0};
    siginfo_t si;
    printf("sigtimedwait:");
    while (sigtimedwait(&s, &si, &zero) > 0) printf(" %d/%d", si.si_signo - SIGRTMIN, si.si_value.sival_int);
    printf(" (%s)\n", strerror(errno));

    // And through a signalfd.
    int fd = signalfd(-1, &s, 0);
    sigqueue(getpid(), SIGRTMIN, (union sigval){.sival_int = 8});
    kill(getpid(), SIGUSR2);
    struct signalfd_siginfo info[4];
    ssize_t n = read(fd, info, sizeof info);
    printf("signalfd: %zd records\n", n / (ssize_t)sizeof info[0]);
    for (int i = 0; i < n / (ssize_t)sizeof info[0]; i++)
        printf("  signo %s code %d pid ok %d uid ok %d int %d\n",
               info[i].ssi_signo == (unsigned)SIGUSR2 ? "SIGUSR2" : "SIGRTMIN", info[i].ssi_code,
               info[i].ssi_pid == (unsigned)getpid(), info[i].ssi_uid == getuid(),
               info[i].ssi_int);
    close(fd);
    sigprocmask(SIG_SETMASK, &old, NULL);
    signal(SIGRTMIN, SIG_DFL);
    signal(SIGUSR2, SIG_DFL);
}

static void raise_term(void) { raise(SIGTERM); }

static void child_info(void) {
    sigset_t s, old;
    sigemptyset(&s);
    sigaddset(&s, SIGCHLD);
    sigprocmask(SIG_BLOCK, &s, &old);
    for (int which = 0; which < 3; which++) {
        fflush(stdout);
        pid_t pid = fork();
        if (pid == 0) {
            if (which == 1) raise_term();
            if (which == 2) null_write();
            _exit(7);
        }
        siginfo_t si;
        sigwaitinfo(&s, &si);
        // Whether a crash dumps core (CLD_DUMPED) depends on the host.
        int code = si.si_code == CLD_DUMPED ? CLD_KILLED : si.si_code;
        printf("SIGCHLD: signo %d code %d pid ok %d status %d\n", si.si_signo, code,
               si.si_pid == pid, si.si_status);
        waitpid(pid, NULL, 0);
    }
    sigprocmask(SIG_SETMASK, &old, NULL);
}

static void timer_info(void) {
    sigset_t s, old;
    sigemptyset(&s);
    sigaddset(&s, SIGRTMIN + 1);
    sigaddset(&s, SIGALRM);
    sigprocmask(SIG_BLOCK, &s, &old);
    struct sigevent ev;
    memset(&ev, 0, sizeof ev);
    ev.sigev_notify = SIGEV_SIGNAL;
    ev.sigev_signo = SIGRTMIN + 1;
    ev.sigev_value.sival_int = 99;
    timer_t t;
    timer_create(CLOCK_MONOTONIC, &ev, &t);
    struct itimerspec spec = {.it_value = {0, 1000000}};
    timer_settime(t, 0, &spec, NULL);
    siginfo_t si;
    sigwaitinfo(&s, &si);
    printf("POSIX timer: signo +%d code %d value %d overrun %d\n", si.si_signo - SIGRTMIN,
           si.si_code, si.si_value.sival_int, si.si_overrun);
    timer_delete(t);

    struct itimerval it = {.it_value = {0, 1000}};
    setitimer(ITIMER_REAL, &it, NULL);
    sigwaitinfo(&s, &si);
    printf("setitimer: signo %d code %#x pid %d\n", si.si_signo, (unsigned)si.si_code,
           si.si_pid);
    sigprocmask(SIG_SETMASK, &old, NULL);
}

// ---- Preemption ---------------------------------------------------------

static volatile int started, preempted;
static pthread_t spinner;

static void on_urg(int sig, siginfo_t *si, void *uc) {
    (void)sig;
    (void)uc;
    preempted = pthread_equal(pthread_self(), spinner) && si->si_code == SI_TKILL ? 1 : 2;
}

static void *spin(void *arg) {
    (void)arg;
    started = 1;
    while (!preempted) {
    }
    return NULL;
}

static void preemption(void) {
    handle(SIGURG, on_urg, SA_RESTART);
    pthread_create(&spinner, NULL, spin, NULL);
    while (!started) sched_yield();
    pthread_kill(spinner, SIGURG);
    pthread_join(spinner, NULL);
    printf("spinning thread preempted by SIGURG: %d\n", preempted);
}

int main(void) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    faults();
    fatal_faults();
    altstacks();
    senders();
    queued();
    child_info();
    timer_info();
    preemption();
    return 0;
}
