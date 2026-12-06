// Job control and pseudo-terminals: stopping and continuing processes
// (SIGSTOP, SIGTSTP, handled and ignored stop signals, SIGKILL on a stopped
// process, SIGCONT discarding a pending stop), what parents see (wait4's
// WUNTRACED and WCONTINUED, waitid with WNOWAIT, SIGCHLD's si_code,
// SA_NOCLDSTOP), and terminals: /dev/ptmx and /dev/pts (unlocking, names,
// ttyname, echo, canonical and raw input, output processing, poll, window
// size), sessions and controlling terminals (setsid, TIOCSCTTY, /dev/tty,
// the foreground process group), Ctrl-C and Ctrl-Z typed on the master,
// background processes reading (SIGTTIN, EIO when ignored) and writing
// (TOSTOP, SIGTTOU) or changing the foreground group, SIGHUP when the
// session leader exits, and hang-ups when either side closes.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/wait.h>
#include <termios.h>
#include <unistd.h>

static const char *err(long r) {
    return r >= 0 ? "ok" : strerror(errno);
}

static const char *describe(int status) {
    static char buf[64];
    if (WIFEXITED(status)) {
        snprintf(buf, sizeof buf, "exited %d", WEXITSTATUS(status));
    } else if (WIFSIGNALED(status)) {
        snprintf(buf, sizeof buf, "killed by %s", strsignal(WTERMSIG(status)));
    } else if (WIFSTOPPED(status)) {
        snprintf(buf, sizeof buf, "stopped by %s", strsignal(WSTOPSIG(status)));
    } else if (WIFCONTINUED(status)) {
        snprintf(buf, sizeof buf, "continued");
    } else {
        snprintf(buf, sizeof buf, "status %#x", status);
    }
    return buf;
}

static volatile int codes[16], ncodes;

static void on_chld(int sig, siginfo_t *si, void *uc) {
    (void)sig;
    (void)uc;
    if (ncodes < 16) codes[ncodes++] = si->si_code;
}

static void print_codes(const char *what) {
    static const char *names[] = {"?", "EXITED", "KILLED", "DUMPED", "TRAPPED", "STOPPED",
                                  "CONTINUED"};
    printf("%s:", what);
    for (int i = 0; i < ncodes; i++) printf(" %s", codes[i] >= 1 && codes[i] <= 6 ? names[codes[i]] : "?");
    printf("\n");
    ncodes = 0;
}

static void on_chld_flags(int flags) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = on_chld;
    sa.sa_flags = SA_SIGINFO | SA_RESTART | flags;
    sigaction(SIGCHLD, &sa, NULL);
}

// ---- Stopping and continuing ----------------------------------------------

static void stops(void) {
    on_chld_flags(0);
    int status;
    int go[2];
    pipe(go);
    pid_t pid = fork();
    if (pid == 0) {
        raise(SIGSTOP);
        char c;
        read(go[0], &c, 1);
        _exit(3);
    }
    waitpid(pid, &status, WUNTRACED);
    printf("child: %s\n", describe(status));
    printf("reported once: %d\n", waitpid(pid, &status, WUNTRACED | WNOHANG));
    printf("without WUNTRACED, WNOHANG: %d\n", waitpid(pid, &status, WNOHANG));
    kill(pid, SIGCONT);
    waitpid(pid, &status, WCONTINUED);
    printf("child: %s\n", describe(status));
    write(go[1], "g", 1);
    waitpid(pid, &status, 0);
    printf("child: %s\n", describe(status));
    print_codes("SIGCHLD codes");
    close(go[0]);
    close(go[1]);

    // (Not SA_NOCLDSTOP: qemu does not pass it on to the host.)
    pid = fork();
    if (pid == 0) {
        raise(SIGTSTP);
        _exit(4);
    }
    waitpid(pid, &status, WUNTRACED);
    printf("SIGTSTP's default: %s\n", describe(status));
    kill(pid, SIGCONT);
    waitpid(pid, &status, 0);
    printf("then %s\n", describe(status));
    signal(SIGCHLD, SIG_DFL);
    ncodes = 0;
}

static void waitids(void) {
    pid_t pid = fork();
    if (pid == 0) {
        raise(SIGTTOU);
        _exit(0);
    }
    siginfo_t si;
    memset(&si, 0, sizeof si);
    printf("waitid WSTOPPED|WNOWAIT: %s", err(waitid(P_PID, pid, &si, WSTOPPED | WNOWAIT)));
    printf(", signo %d, code %d, status %d, pid ok %s\n", si.si_signo, si.si_code, si.si_status,
           si.si_pid == pid ? "yes" : "no");
    memset(&si, 0, sizeof si);
    printf("again, without WNOWAIT: %s, code %d\n", err(waitid(P_PID, pid, &si, WSTOPPED)),
           si.si_code);
    si.si_pid = 123;
    printf("again, WNOHANG: %s, pid %d\n", err(waitid(P_ALL, 0, &si, WSTOPPED | WNOHANG)),
           si.si_pid);
    kill(pid, SIGKILL);
    memset(&si, 0, sizeof si);
    printf("waitid WEXITED after SIGKILL: %s, code %d, status %d\n",
           err(waitid(P_PGID, getpgrp(), &si, WEXITED)), si.si_code, si.si_status);
    printf("waitid without event flags: %s\n", err(waitid(P_ALL, 0, &si, WNOHANG)));
    printf("waitid with no children: %s\n", err(waitid(P_ALL, 0, &si, WEXITED)));
    printf("waitid P_PIDFD on a bad fd: %s\n", err(waitid(3, 99, &si, WEXITED)));
}

static volatile int tstp;

static void on_tstp(int sig) {
    (void)sig;
    tstp = 1;
}

static void dispositions(void) {
    int status, go[2];
    pipe(go);
    pid_t pid = fork();
    if (pid == 0) {
        signal(SIGTSTP, on_tstp);
        sigset_t block, old;
        sigemptyset(&block);
        sigaddset(&block, SIGTSTP);
        sigprocmask(SIG_BLOCK, &block, &old);
        write(go[1], "r", 1);
        while (!tstp) sigsuspend(&old);
        _exit(5);
    }
    char c;
    read(go[0], &c, 1);
    kill(pid, SIGTSTP);
    waitpid(pid, &status, WUNTRACED);
    printf("SIGTSTP with a handler: %s\n", describe(status));

    pid = fork();
    if (pid == 0) {
        signal(SIGTSTP, SIG_IGN);
        write(go[1], "r", 1);
        for (;;) pause();
    }
    read(go[0], &c, 1);
    kill(pid, SIGTSTP);
    usleep(20000);
    printf("ignored SIGTSTP, WNOHANG: %d\n", waitpid(pid, &status, WUNTRACED | WNOHANG));
    kill(pid, SIGSTOP);
    waitpid(pid, &status, WUNTRACED);
    printf("SIGSTOP anyway: %s\n", describe(status));
    kill(pid, SIGKILL);
    waitpid(pid, &status, 0);
    printf("SIGKILL while stopped: %s\n", describe(status));

    // SIGCONT throws away a stop signal that is pending.
    int back[2];
    pipe(back);
    pid = fork();
    if (pid == 0) {
        sigset_t block;
        sigemptyset(&block);
        sigaddset(&block, SIGTSTP);
        sigprocmask(SIG_BLOCK, &block, NULL);
        write(go[1], "r", 1);
        read(back[0], &c, 1);
        sigset_t pending;
        sigpending(&pending);
        _exit(sigismember(&pending, SIGTSTP) ? 1 : 0);
    }
    read(go[0], &c, 1);
    kill(pid, SIGTSTP);
    kill(pid, SIGCONT);
    write(back[1], "g", 1);
    waitpid(pid, &status, 0);
    printf("SIGTSTP pending, then SIGCONT: %s (0: discarded)\n", describe(status));
    close(go[0]);
    close(go[1]);
    close(back[0]);
    close(back[1]);
}

// ---- Pseudo-terminals ---------------------------------------------------------

static void print_escaped(const char *what, const char *buf, ssize_t n) {
    printf("%s: ", what);
    if (n < 0) {
        printf("%s\n", strerror(errno));
        return;
    }
    printf("\"");
    for (ssize_t i = 0; i < n; i++) {
        unsigned char c = buf[i];
        if (c == '\n') printf("\\n");
        else if (c == '\r') printf("\\r");
        else if (c < 0x20 || c >= 0x7f) printf("\\x%02x", c);
        else printf("%c", c);
    }
    printf("\"\n");
}

/// Everything `fd` has until it stays quiet for a moment.
static void drain(const char *what, int fd) {
    char buf[1024];
    ssize_t total = 0;
    struct pollfd p = {fd, POLLIN, 0};
    while (total < (ssize_t)sizeof buf && poll(&p, 1, 200) == 1 && (p.revents & POLLIN)) {
        ssize_t n = read(fd, buf + total, sizeof buf - total);
        if (n <= 0) break;
        total += n;
    }
    print_escaped(what, buf, total);
}

static void raw(int fd, int on) {
    struct termios t;
    tcgetattr(fd, &t);
    if (on) {
        cfmakeraw(&t);
    } else {
        t.c_iflag |= ICRNL;
        t.c_oflag |= OPOST | ONLCR;
        t.c_lflag |= ICANON | ECHO | ISIG | IEXTEN;
    }
    tcsetattr(fd, TCSANOW, &t);
}

static void ptys(void) {
    int locked = posix_openpt(O_RDWR | O_NOCTTY);
    grantpt(locked);
    printf("open a locked slave: %s\n", err(open(ptsname(locked), O_RDWR | O_NOCTTY)));
    close(locked);

    int m = posix_openpt(O_RDWR | O_NOCTTY);
    printf("posix_openpt: %s\n", err(m));
    printf("grantpt: %s, unlockpt: %s\n", err(grantpt(m)), err(unlockpt(m)));
    char name[64];
    snprintf(name, sizeof name, "%s", ptsname(m));
    unsigned n = 999;
    ioctl(m, TIOCGPTN, &n);
    char expected[64];
    snprintf(expected, sizeof expected, "/dev/pts/%u", n);
    printf("ptsname matches TIOCGPTN: %s\n", strcmp(name, expected) == 0 ? "yes" : "no");
    int s = open(name, O_RDWR | O_NOCTTY);
    printf("open the slave: %s\n", err(s));
    printf("isatty: master %d, slave %d\n", isatty(m), isatty(s));
    char *tn = ttyname(s);
    printf("ttyname(slave) is its name: %s\n", tn && strcmp(tn, name) == 0 ? "yes" : "no");
    struct stat st;
    stat(name, &st);
    printf("slave: char device %s, major %u, minor is its number %s, mine %s, mode %o\n",
           S_ISCHR(st.st_mode) ? "yes" : "no", major(st.st_rdev),
           minor(st.st_rdev) == n ? "yes" : "no", st.st_uid == getuid() ? "yes" : "no",
           st.st_mode & 0777);
    fstat(m, &st);
    printf("master: char device %s, %u:%u\n", S_ISCHR(st.st_mode) ? "yes" : "no",
           major(st.st_rdev), minor(st.st_rdev));
    printf("TIOCGPTN on the slave: %s\n", err(ioctl(s, TIOCGPTN, &n)));
    printf("tcgetpgrp of a terminal that is not ours: %s\n", err(tcgetpgrp(s)));

    char buf[256];
    write(m, "abc\n", 4);
    print_escaped("slave reads", buf, read(s, buf, sizeof buf));
    drain("master sees the echo", m);
    write(s, "out\n", 4);
    drain("master reads the slave's output", m);

    struct pollfd p = {s, POLLIN, 0};
    write(m, "x", 1);
    printf("poll slave with half a line: %d\n", poll(&p, 1, 100));
    write(m, "\x7fyz\n", 4);
    printf("poll slave with the line: %d\n", poll(&p, 1, 1000));
    print_escaped("slave reads", buf, read(s, buf, sizeof buf));
    drain("echo with an erase", m);

    raw(s, 1);
    write(m, "q\r", 2);
    usleep(20000);
    print_escaped("raw slave reads", buf, read(s, buf, sizeof buf));
    write(s, "a\nb", 3);
    drain("raw output", m);
    raw(s, 0);

    struct winsize ws = {.ws_row = 33, .ws_col = 77}, got;
    ioctl(m, TIOCSWINSZ, &ws);
    ioctl(s, TIOCGWINSZ, &got);
    printf("window size through the master: %dx%d\n", got.ws_row, got.ws_col);
    int avail = -1;
    write(m, "pending\n", 8);
    usleep(20000);
    ioctl(s, FIONREAD, &avail);
    printf("FIONREAD: %d\n", avail);
    tcflush(s, TCIFLUSH);
    ioctl(s, FIONREAD, &avail);
    printf("after tcflush: %d\n", avail);
    drain("echo", m);

    // A session on the terminal.
    int report[2];
    pipe(report);
    prctl(PR_SET_CHILD_SUBREAPER, 1);
    pid_t leader = fork();
    if (leader == 0) {
        close(m);
        close(report[0]);
        printf("leader: setsid %s, TIOCSCTTY %s\n", err(setsid()), err(ioctl(s, TIOCSCTTY, 0)));
        printf("leader: foreground group is us: %s, session id %s\n",
               tcgetpgrp(s) == getpid() ? "yes" : "no",
               tcgetsid(s) == getpid() ? "ours" : "other");
        int tty = open("/dev/tty", O_RDWR);
        printf("leader: /dev/tty: %s\n", err(tty));
        close(tty);

        sigset_t block, old;
        sigemptyset(&block);
        sigaddset(&block, SIGINT);
        sigaddset(&block, SIGWINCH);
        sigprocmask(SIG_BLOCK, &block, &old);
        write(report[1], "1", 1);
        siginfo_t si;
        int sig = sigwaitinfo(&block, &si);
        printf("leader: got %s\n", strsignal(sig));
        sig = sigwaitinfo(&block, &si);
        printf("leader: got %s\n", strsignal(sig));
        sigprocmask(SIG_SETMASK, &old, NULL);

        int status;
        struct { const char *what; int read, ignore, tostop; } jobs[] = {
            {"background read", 1, 0, 0},
            {"background read, SIGTTIN ignored", 1, SIGTTIN, 0},
            {"background write", 0, 0, 0},
            {"background write with TOSTOP", 0, 0, 1},
            {"background write with TOSTOP, SIGTTOU ignored", 0, SIGTTOU, 1},
            {"background tcsetpgrp", 2, 0, 0},
            {"background tcsetpgrp, SIGTTOU ignored", 2, SIGTTOU, 0},
        };
        for (unsigned i = 0; i < sizeof jobs / sizeof *jobs; i++) {
            struct termios t;
            tcgetattr(s, &t);
            if (jobs[i].tostop) t.c_lflag |= TOSTOP;
            else t.c_lflag &= ~TOSTOP;
            tcsetattr(s, TCSANOW, &t);
            pid_t job = fork();
            if (job == 0) {
                setpgid(0, 0);
                if (jobs[i].ignore) signal(jobs[i].ignore, SIG_IGN);
                long r;
                if (jobs[i].read == 1) {
                    r = read(s, buf, sizeof buf);
                } else if (jobs[i].read == 0) {
                    r = write(s, "bg\n", 3);
                } else {
                    r = tcsetpgrp(s, getpgrp());
                    if (r == 0) {
                        // Hand the terminal back: a foreground group may.
                        tcsetpgrp(s, getsid(0));
                    }
                }
                printf("leader: %s: %s\n", jobs[i].what, err(r));
                _exit(0);
            }
            waitpid(job, &status, WUNTRACED);
            if (WIFSTOPPED(status)) {
                printf("leader: %s: %s\n", jobs[i].what, describe(status));
                kill(job, SIGKILL);
                waitpid(job, &status, 0);
            }
        }
        printf("leader: still in the foreground: %s\n", tcgetpgrp(s) == getpid() ? "yes" : "no");
        // As shells do: take the terminal back from jobs without stopping.
        signal(SIGTTOU, SIG_IGN);

        // Ctrl-Z for a foreground job.
        int fg[2];
        pipe(fg);
        pid_t job = fork();
        if (job == 0) {
            setpgid(0, 0);
            read(fg[0], buf, 1);
            read(s, buf, sizeof buf);
            _exit(0);
        }
        setpgid(job, job);
        tcsetpgrp(s, job);
        write(fg[1], "f", 1);
        write(report[1], "2", 1);
        waitpid(job, &status, WUNTRACED);
        printf("leader: foreground job after Ctrl-Z: %s\n", describe(status));
        tcsetpgrp(s, getpid());
        kill(job, SIGKILL);
        waitpid(job, &status, 0);

        // The leader goes: the foreground job gets SIGHUP.
        job = fork();
        if (job == 0) {
            setpgid(0, 0);
            sigset_t hup;
            sigemptyset(&hup);
            sigaddset(&hup, SIGHUP);
            sigaddset(&hup, SIGCONT);
            sigprocmask(SIG_BLOCK, &hup, NULL);
            write(report[1], "3", 1);
            int got = sigwaitinfo(&hup, NULL);
            char line[64];
            int len = snprintf(line, sizeof line, "%s", strsignal(got));
            write(report[1], line, len);
            _exit(0);
        }
        setpgid(job, job);
        tcsetpgrp(s, job);
        // Give the job time to get ready (it tells the parent), then go.
        usleep(50000);
        _exit(0);
    }
    close(report[1]);
    char c;
    read(report[0], &c, 1);
    write(m, "\x03", 1);
    usleep(20000);
    ws.ws_row = 40;
    ioctl(m, TIOCSWINSZ, &ws);
    read(report[0], &c, 1);
    usleep(50000);
    write(m, "\x1a", 1);
    read(report[0], &c, 1);
    int status;
    waitpid(leader, &status, 0);
    char line[64] = {0};
    read(report[0], line, sizeof line - 1);
    printf("after the leader exits, its foreground job got: %s\n", line);
    pid_t orphan = wait(&status);
    printf("we reap the job: %s\n", orphan > 0 ? "yes" : "no");
    prctl(PR_SET_CHILD_SUBREAPER, 0);
    drain("the terminal showed", m);

    // Hang-ups.
    close(s);
    print_escaped("master read after the slave closed", buf, read(m, buf, sizeof buf));
    p = (struct pollfd){m, POLLIN, 0};
    poll(&p, 1, 0);
    printf("master poll: %s%s\n", p.revents & POLLIN ? "IN " : "", p.revents & POLLHUP ? "HUP" : "");
    close(m);

    m = posix_openpt(O_RDWR | O_NOCTTY);
    grantpt(m);
    unlockpt(m);
    s = open(ptsname(m), O_RDWR | O_NOCTTY);
    write(m, "unread\n", 7);
    usleep(20000);
    close(m);
    print_escaped("slave read after the master closed", buf, read(s, buf, sizeof buf));
    print_escaped("and again", buf, read(s, buf, sizeof buf));
    printf("slave write: %s\n", err(write(s, "x", 1)));
    p = (struct pollfd){s, POLLIN | POLLOUT, 0};
    poll(&p, 1, 0);
    printf("slave poll: %s%s%s\n", p.revents & POLLIN ? "IN " : "", p.revents & POLLOUT ? "OUT " : "",
           p.revents & POLLHUP ? "HUP" : "");
    close(s);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    stops();
    waitids();
    dispositions();
    ptys();
    return 0;
}
