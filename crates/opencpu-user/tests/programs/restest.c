// Resources and accounting: resource limits (getrlimit, setrlimit,
// prlimit) and what they enforce (RLIMIT_NOFILE on every way to get a
// descriptor, RLIMIT_FSIZE with SIGXFSZ, RLIMIT_NPROC), CPU time
// (getrusage for the process, a thread and children, times, wait4's
// rusage, the CPU-time clocks, clock_getcpuclockid), nice values
// (getpriority, setpriority, inheritance), prctl (names, the parent-death
// signal, child subreapers, dumpable, unknown options), getcpu and CPU
// affinity.
//
// Run as an ordinary user. Prints booleans for times, which vary from run
// to run, and nothing that depends on the machine (its CPUs, its limits).
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/times.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static const char *err(int r) {
    return r == 0 ? "ok" : strerror(errno);
}

static long ns_of(clockid_t clock) {
    struct timespec ts;
    if (clock_gettime(clock, &ts) != 0) return -1;
    return ts.tv_sec * 1000000000L + ts.tv_nsec;
}

static long usec(struct timeval tv) {
    return tv.tv_sec * 1000000L + tv.tv_usec;
}

/// Spins until this process has used `ms` milliseconds of CPU time.
static void burn(long ms) {
    long start = ns_of(CLOCK_PROCESS_CPUTIME_ID);
    volatile unsigned long x = 0;
    while (ns_of(CLOCK_PROCESS_CPUTIME_ID) - start < ms * 1000000L) {
        for (int i = 0; i < 1000; i++) x += i;
    }
}

// ---- Limits ---------------------------------------------------------------

static void nofile(void) {
    struct rlimit old, rl;
    getrlimit(RLIMIT_NOFILE, &old);
    rl.rlim_cur = 16;
    rl.rlim_max = 32;
    printf("set NOFILE 16/32: %s\n", err(setrlimit(RLIMIT_NOFILE, &rl)));
    getrlimit(RLIMIT_NOFILE, &rl);
    printf("NOFILE now %ld/%ld\n", (long)rl.rlim_cur, (long)rl.rlim_max);

    int last = -1;
    for (;;) {
        int fd = open("/dev/null", O_RDONLY);
        if (fd < 0) {
            printf("open stops after fd %d: %s\n", last, strerror(errno));
            break;
        }
        last = fd;
    }
    int p[2];
    printf("pipe at the limit: %s\n", err(pipe(p)));
    printf("dup at the limit: %s\n", dup(0) < 0 ? strerror(errno) : "ok");
    close(last);
    printf("dup2 to 16: %s\n", dup2(0, 16) < 0 ? strerror(errno) : "ok");
    printf("F_DUPFD from 16: %s\n", fcntl(0, F_DUPFD, 16) < 0 ? strerror(errno) : "ok");
    printf("dup2 to 15: %s\n", dup2(0, 15) == 15 ? "ok" : strerror(errno));
    for (int fd = 3; fd <= last; fd++) close(fd);

    rl.rlim_cur = 64;
    rl.rlim_max = 32;
    printf("soft above hard: %s\n", err(setrlimit(RLIMIT_NOFILE, &rl)));
    rl.rlim_cur = 32;
    rl.rlim_max = 64;
    printf("raise the hard limit: %s\n", err(setrlimit(RLIMIT_NOFILE, &rl)));
    rl.rlim_cur = 32;
    rl.rlim_max = 32;
    printf("soft up to hard: %s\n", err(setrlimit(RLIMIT_NOFILE, &rl)));
    printf("unknown resource: %s\n", err(getrlimit(99, &rl)));
    (void)old;
}

static volatile int xfsz;

static void on_xfsz(int sig) {
    (void)sig;
    xfsz++;
}

static void fsize(void) {
    char path[] = "/tmp/restest.XXXXXX";
    int fd = mkstemp(path);
    unlink(path);
    signal(SIGXFSZ, on_xfsz);
    struct rlimit rl = {10000, RLIM_INFINITY};
    printf("set FSIZE 10000: %s\n", err(setrlimit(RLIMIT_FSIZE, &rl)));
    static char buf[8000];
    printf("write 8000: %zd\n", write(fd, buf, 8000));
    printf("write 4000 more: %zd\n", write(fd, buf, 4000));
    ssize_t n = write(fd, buf, 10);
    printf("write past the limit: %zd (%s), SIGXFSZ %d\n", n, strerror(errno), xfsz);
    printf("pwrite below the limit: %zd\n", pwrite(fd, buf, 100, 0));
    printf("ftruncate past it: %s, SIGXFSZ %d\n", err(ftruncate(fd, 20000)), xfsz);
    printf("ftruncate below it: %s\n", err(ftruncate(fd, 5000)));
    close(fd);
    rl.rlim_cur = RLIM_INFINITY;
    setrlimit(RLIMIT_FSIZE, &rl);
    signal(SIGXFSZ, SIG_DFL);
}

static void nproc(void) {
    struct rlimit old, rl;
    getrlimit(RLIMIT_NPROC, &old);
    rl.rlim_cur = 1;
    rl.rlim_max = old.rlim_max;
    setrlimit(RLIMIT_NPROC, &rl);
    pid_t pid = fork();
    if (pid == 0) _exit(0);
    printf("fork over NPROC: %s\n", pid < 0 ? strerror(errno) : "forked");
    if (pid > 0) waitpid(pid, NULL, 0);
    setrlimit(RLIMIT_NPROC, &old);
}

static void inherited(void) {
    struct rlimit rl = {20, 32};
    setrlimit(RLIMIT_NOFILE, &rl);
    pid_t pid = fork();
    if (pid == 0) {
        struct rlimit c;
        getrlimit(RLIMIT_NOFILE, &c);
        printf("child sees NOFILE %ld/%ld\n", (long)c.rlim_cur, (long)c.rlim_max);
        fflush(stdout);
        pause();
        _exit(0);
    }
    struct rlimit theirs;
    usleep(1000);
    printf("prlimit of the child: %s",
           err(prlimit(pid, RLIMIT_NOFILE, NULL, &theirs)));
    printf(", %ld/%ld\n", (long)theirs.rlim_cur, (long)theirs.rlim_max);
    struct rlimit lower = {10, 32};
    printf("prlimit sets the child's: %s\n", err(prlimit(pid, RLIMIT_NOFILE, &lower, NULL)));
    prlimit(pid, RLIMIT_NOFILE, NULL, &theirs);
    printf("child's now %ld/%ld\n", (long)theirs.rlim_cur, (long)theirs.rlim_max);
    kill(pid, SIGKILL);
    waitpid(pid, NULL, 0);
    printf("prlimit of a reaped child: %s\n",
           err(prlimit(pid, RLIMIT_NOFILE, NULL, &theirs)));
}

// ---- CPU time -------------------------------------------------------------

static void *spin_thread(void *arg) {
    (void)arg;
    long start = ns_of(CLOCK_THREAD_CPUTIME_ID);
    volatile unsigned long x = 0;
    while (ns_of(CLOCK_THREAD_CPUTIME_ID) - start < 20000000L) {
        for (int i = 0; i < 1000; i++) x += i;
    }
    struct rusage ru;
    getrusage(RUSAGE_THREAD, &ru);
    printf("thread: RUSAGE_THREAD utime >= 20 ms: %s\n",
           usec(ru.ru_utime) + usec(ru.ru_stime) >= 20000 ? "yes" : "no");
    return NULL;
}

static void cpu(void) {
    long t0 = ns_of(CLOCK_PROCESS_CPUTIME_ID);
    long th0 = ns_of(CLOCK_THREAD_CPUTIME_ID);
    burn(30);
    long t1 = ns_of(CLOCK_PROCESS_CPUTIME_ID);
    long th1 = ns_of(CLOCK_THREAD_CPUTIME_ID);
    printf("process CPU clock advanced 30 ms: %s\n", t1 - t0 >= 30000000L ? "yes" : "no");
    printf("thread CPU clock advanced too: %s\n", th1 - th0 >= 30000000L ? "yes" : "no");

    struct rusage ru;
    getrusage(RUSAGE_SELF, &ru);
    printf("RUSAGE_SELF counts it: %s\n",
           usec(ru.ru_utime) + usec(ru.ru_stime) >= 30000 ? "yes" : "no");
    printf("maxrss is set: %s\n", ru.ru_maxrss > 0 ? "yes" : "no");

    pthread_t t;
    pthread_create(&t, NULL, spin_thread, NULL);
    pthread_join(t, NULL);
    long t2 = ns_of(CLOCK_PROCESS_CPUTIME_ID);
    printf("process clock includes the thread: %s\n", t2 - t1 >= 20000000L ? "yes" : "no");

    getrusage(RUSAGE_CHILDREN, &ru);
    long before = usec(ru.ru_utime) + usec(ru.ru_stime);
    struct tms tm0;
    times(&tm0);
    pid_t pid = fork();
    if (pid == 0) {
        burn(50);
        _exit(0);
    }
    clockid_t theirs;
    printf("clock_getcpuclockid of the child: %s\n",
           (errno = clock_getcpuclockid(pid, &theirs)) == 0 ? "ok" : strerror(errno));
    printf("its clock reads: %s\n", ns_of(theirs) >= 0 ? "yes" : "no");
    struct rusage child;
    int status;
    wait4(pid, &status, 0, &child);
    printf("wait4 rusage >= 50 ms: %s\n",
           usec(child.ru_utime) + usec(child.ru_stime) >= 50000 ? "yes" : "no");
    getrusage(RUSAGE_CHILDREN, &ru);
    long after = usec(ru.ru_utime) + usec(ru.ru_stime);
    printf("RUSAGE_CHILDREN grew by >= 50 ms: %s\n", after - before >= 50000 ? "yes" : "no");
    struct tms tm1;
    clock_t ticks = times(&tm1);
    printf("times: cutime+cstime grew by >= 3 ticks: %s\n",
           (tm1.tms_cutime + tm1.tms_cstime) - (tm0.tms_cutime + tm0.tms_cstime) >= 3 ? "yes"
                                                                                       : "no");
    printf("times: utime+stime >= 5 ticks: %s, return value positive: %s\n",
           tm1.tms_utime + tm1.tms_stime >= 5 ? "yes" : "no", ticks > 0 ? "yes" : "no");
    printf("clock_getcpuclockid of a reaped child: %s\n",
           (errno = clock_getcpuclockid(pid, &theirs)) == 0 ? "ok" : strerror(errno));
    printf("RUSAGE_BOTH: %s\n", err(getrusage(-2, &ru)));
}

// ---- Priorities, prctl, CPUs ------------------------------------------------

static void priority(void) {
    errno = 0;
    printf("nice starts at %d\n", getpriority(PRIO_PROCESS, 0));
    printf("set 5: %s\n", err(setpriority(PRIO_PROCESS, 0, 5)));
    printf("now %d\n", getpriority(PRIO_PROCESS, getpid()));
    printf("set 4 (higher priority): %s\n", err(setpriority(PRIO_PROCESS, 0, 4)));
    printf("set 30 (clamped): %s, now %d\n", err(setpriority(PRIO_PROCESS, 0, 30)),
           getpriority(PRIO_PROCESS, 0));
    pid_t pid = fork();
    if (pid == 0) {
        printf("child inherits %d\n", getpriority(PRIO_PROCESS, 0));
        _exit(0);
    }
    waitpid(pid, NULL, 0);
    errno = 0;
    int r = getpriority(PRIO_PROCESS, pid);
    printf("getpriority of a reaped child: %d %s\n", r, strerror(errno));
    printf("bad which: %s\n", err(setpriority(7, 0, 0)));
}

static volatile int got_usr1;

static void on_usr1(int sig) {
    (void)sig;
    got_usr1 = 1;
}

static void prctls(void) {
    char name[32] = {0};
    printf("PR_SET_NAME: %s\n", err(prctl(PR_SET_NAME, "restest-worker-long")));
    prctl(PR_GET_NAME, name);
    printf("PR_GET_NAME: %s\n", name);
    printf("dumpable: %d\n", prctl(PR_GET_DUMPABLE));
    printf("set dumpable 2: %s\n", err(prctl(PR_SET_DUMPABLE, 2)));
    int sig = -1;
    prctl(PR_GET_PDEATHSIG, &sig);
    printf("pdeathsig starts at %d\n", sig);
    printf("bad pdeathsig: %s\n", err(prctl(PR_SET_PDEATHSIG, 99)));
    printf("unknown option: %s\n", err(prctl(9999, 0, 0, 0, 0)));
    printf("no_new_privs: %d\n", prctl(PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0));

    // A grandchild asks for SIGUSR1 when its parent dies, and is adopted
    // by this process, a subreaper.
    printf("subreaper: %s\n", err(prctl(PR_SET_CHILD_SUBREAPER, 1)));
    int is = -1;
    prctl(PR_GET_CHILD_SUBREAPER, &is);
    printf("is a subreaper: %d\n", is);
    int ready[2], report[2];
    pipe(ready);
    pipe(report);
    pid_t middle = fork();
    if (middle == 0) {
        pid_t grandchild = fork();
        if (grandchild == 0) {
            signal(SIGUSR1, on_usr1);
            sigset_t block, old;
            sigemptyset(&block);
            sigaddset(&block, SIGUSR1);
            sigprocmask(SIG_BLOCK, &block, &old);
            prctl(PR_SET_PDEATHSIG, SIGUSR1);
            int mine = 0;
            prctl(PR_GET_PDEATHSIG, &mine);
            write(ready[1], "r", 1);
            while (!got_usr1) sigsuspend(&old);
            char line[64];
            int n = snprintf(line, sizeof line, "%d %d", mine, getppid());
            write(report[1], line, n);
            _exit(0);
        }
        char c;
        read(ready[0], &c, 1);
        _exit(0);
    }
    waitpid(middle, NULL, 0);
    char line[64] = {0};
    read(report[0], line, sizeof line - 1);
    int mine, ppid;
    sscanf(line, "%d %d", &mine, &ppid);
    printf("grandchild had pdeathsig %d, got SIGUSR1, adopted by us: %s\n", mine,
           ppid == getpid() ? "yes" : "no");
    int status;
    pid_t reaped = wait(&status);
    printf("we reap it: %s, status %d\n", reaped > 0 ? "yes" : "no", WEXITSTATUS(status));
    prctl(PR_SET_CHILD_SUBREAPER, 0);
}

static void cpus(void) {
    unsigned cpu = 99, node = 99;
    printf("getcpu: %s, node %u\n", err(syscall(SYS_getcpu, &cpu, &node, NULL)), node);
    cpu_set_t set;
    CPU_ZERO(&set);
    CPU_SET(0, &set);
    printf("affinity to CPU 0: %s\n", err(sched_setaffinity(0, sizeof set, &set)));
    CPU_ZERO(&set);
    sched_getaffinity(0, sizeof set, &set);
    printf("affinity is CPU 0 only: %s\n", CPU_COUNT(&set) == 1 && CPU_ISSET(0, &set) ? "yes" : "no");
    CPU_ZERO(&set);
    CPU_SET(1000, &set);
    printf("affinity to no CPU that exists: %s\n", err(sched_setaffinity(0, sizeof set, &set)));
    // musl's sched_getscheduler and sched_setscheduler are stubs: ask the
    // kernel directly.
    printf("scheduler: %ld\n", syscall(SYS_sched_getscheduler, 0));
    printf("SCHED_FIFO range: %d-%d\n", sched_get_priority_min(SCHED_FIFO),
           sched_get_priority_max(SCHED_FIFO));
    struct sched_param sp;
    memset(&sp, 0, sizeof sp);
    sp.sched_priority = 10;
    printf("SCHED_FIFO as a user: %s\n",
           err(syscall(SYS_sched_setscheduler, 0, SCHED_FIFO, &sp)));
    sp.sched_priority = 0;
    printf("SCHED_BATCH: %s, now %ld\n", err(syscall(SYS_sched_setscheduler, 0, SCHED_BATCH, &sp)),
           syscall(SYS_sched_getscheduler, 0));
    printf("back to SCHED_OTHER: %s\n",
           err(syscall(SYS_sched_setscheduler, 0, SCHED_OTHER, &sp)));
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    nofile();
    fsize();
    nproc();
    inherited();
    cpu();
    priority();
    prctls();
    cpus();
    return 0;
}
