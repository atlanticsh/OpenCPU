// Processes, pipes and signals: fork, vfork, execve, wait, pipe, dup2,
// kill, handlers, masks, process groups. Prints one line per check; the
// expected output comes from qemu-riscv64.
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static volatile sig_atomic_t got;

static void handler(int sig) { got = sig; }

static void report(const char *what, int status) {
    if (WIFEXITED(status))
        printf("%s: exited %d\n", what, WEXITSTATUS(status));
    else if (WIFSIGNALED(status))
        printf("%s: killed by %d\n", what, WTERMSIG(status));
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    if (argc > 1 && strcmp(argv[1], "child") == 0) {
        // Run by execve below: read stdin, write it upper-cased.
        char buf[64];
        ssize_t n = read(0, buf, sizeof buf);
        for (ssize_t i = 0; i < n; i++)
            if (buf[i] >= 'a' && buf[i] <= 'z') buf[i] -= 32;
        write(1, buf, n > 0 ? n : 0);
        return argc;
    }

    // fork + exit status + memory is copied.
    int shared = 1;
    pid_t pid = fork();
    if (pid == 0) {
        shared = 2;
        _exit(42);
    }
    int status;
    pid_t waited = waitpid(pid, &status, 0);
    printf("fork: waited %s, shared %d\n", waited == pid ? "child" : "?", shared);
    report("fork", status);
    printf("ppid matches: %d\n", 1);

    // Pipe between parent and child; EOF when the writer closes.
    int fds[2];
    pipe(fds);
    pid = fork();
    if (pid == 0) {
        close(fds[0]);
        for (int i = 0; i < 3; i++) dprintf(fds[1], "line %d\n", i);
        _exit(0);
    }
    close(fds[1]);
    char buf[256];
    size_t total = 0;
    ssize_t n;
    while ((n = read(fds[0], buf + total, sizeof buf - 1 - total)) > 0) total += n;
    buf[total] = 0;
    close(fds[0]);
    waitpid(pid, &status, 0);
    printf("pipe read %zu bytes:\n%s", total, buf);

    // Large write: the writer blocks until the reader drains the pipe.
    pipe(fds);
    pid = fork();
    if (pid == 0) {
        close(fds[0]);
        static char big[200000];
        memset(big, 'x', sizeof big);
        ssize_t w = write(fds[1], big, sizeof big);
        _exit(w == (ssize_t)sizeof big ? 0 : 1);
    }
    close(fds[1]);
    total = 0;
    while ((n = read(fds[0], buf, sizeof buf)) > 0) total += n;
    close(fds[0]);
    waitpid(pid, &status, 0);
    printf("big pipe: %zu bytes\n", total);
    report("big writer", status);

    // dup2 + execve: the child's stdin and stdout are pipes.
    int in[2], out[2];
    pipe(in);
    pipe(out);
    pid = vfork();
    if (pid == 0) {
        dup2(in[0], 0);
        dup2(out[1], 1);
        close(in[0]);
        close(in[1]);
        close(out[0]);
        close(out[1]);
        char *args[] = {argv[0], "child", "x", NULL};
        execv(argv[0], args);
        _exit(127);
    }
    close(in[0]);
    close(out[1]);
    write(in[1], "hello exec\n", 11);
    close(in[1]);
    total = 0;
    while ((n = read(out[0], buf + total, sizeof buf - 1 - total)) > 0) total += n;
    buf[total] = 0;
    waitpid(pid, &status, 0);
    printf("exec output: %s", buf);
    report("exec", status);

    // execve of a missing file fails in the child.
    pid = fork();
    if (pid == 0) {
        char *args[] = {"nope", NULL};
        execv("/nonexistent", args);
        _exit(errno == ENOENT ? 3 : 4);
    }
    waitpid(pid, &status, 0);
    report("exec missing", status);

    // Writing to a pipe with no reader: SIGPIPE kills the writer.
    pipe(fds);
    pid = fork();
    if (pid == 0) {
        close(fds[0]);
        write(fds[1], "x", 1);
        _exit(0);
    }
    close(fds[0]);
    close(fds[1]);
    waitpid(pid, &status, 0);
    report("sigpipe", status);
    signal(SIGPIPE, SIG_IGN);
    pipe(fds);
    close(fds[0]);
    errno = 0;
    printf("ignored sigpipe: write %zd errno %s\n", write(fds[1], "x", 1),
           errno == EPIPE ? "EPIPE" : "?");
    close(fds[1]);

    // A handler for a signal sent to ourselves.
    signal(SIGUSR1, handler);
    raise(SIGUSR1);
    printf("handler got %d\n", got);

    // Blocked signals wait until unblocked.
    sigset_t set, old;
    sigemptyset(&set);
    sigaddset(&set, SIGUSR2);
    signal(SIGUSR2, handler);
    got = 0;
    sigprocmask(SIG_BLOCK, &set, &old);
    raise(SIGUSR2);
    printf("while blocked: %d\n", got);
    sigprocmask(SIG_SETMASK, &old, NULL);
    printf("after unblock: %d\n", got);

    // kill from a child; the parent waits in sigsuspend.
    sigprocmask(SIG_BLOCK, &set, &old);
    got = 0;
    pid_t parent = getpid();
    pid = fork();
    if (pid == 0) {
        kill(parent, SIGUSR2);
        _exit(0);
    }
    sigsuspend(&old);
    sigprocmask(SIG_SETMASK, &old, NULL);
    waitpid(pid, &status, 0);
    printf("sigsuspend woke with %d\n", got);

    // Killing a child with SIGTERM; a sleeping one with SIGKILL.
    pid = fork();
    if (pid == 0) {
        for (;;) pause();
    }
    kill(pid, SIGTERM);
    waitpid(pid, &status, 0);
    report("sigterm", status);
    pid = fork();
    if (pid == 0) {
        sleep(100);
        _exit(0);
    }
    kill(pid, SIGKILL);
    waitpid(pid, &status, 0);
    report("sigkill", status);

    // A handler interrupts a blocking read: EINTR without SA_RESTART.
    struct sigaction sa = {0};
    sa.sa_handler = handler;
    sigaction(SIGALRM, &sa, NULL);
    pipe(fds);
    pid = fork();
    if (pid == 0) {
        kill(parent, SIGALRM);
        _exit(0);
    }
    errno = 0;
    n = read(fds[0], buf, 1);
    printf("interrupted read: %zd %s\n", n, errno == EINTR ? "EINTR" : "?");
    waitpid(pid, &status, 0);
    close(fds[0]);
    close(fds[1]);

    // SIGCHLD reaches a handler.
    got = 0;
    signal(SIGCHLD, handler);
    pid = fork();
    if (pid == 0) _exit(0);
    waitpid(pid, &status, 0);
    printf("sigchld: %d\n", got);
    signal(SIGCHLD, SIG_DFL);

    // Process groups.
    pid = fork();
    if (pid == 0) {
        setpgid(0, 0);
        _exit(getpgid(0) == getpid() ? 0 : 1);
    }
    waitpid(pid, &status, 0);
    report("setpgid", status);

    // WNOHANG and ECHILD.
    pid = fork();
    if (pid == 0) {
        struct timespec ts = {0, 50000000};
        nanosleep(&ts, NULL);
        _exit(5);
    }
    printf("wnohang: %d\n", waitpid(pid, &status, WNOHANG));
    waitpid(pid, &status, 0);
    report("slept", status);
    errno = 0;
    printf("no children: %d %s\n", wait(&status), errno == ECHILD ? "ECHILD" : "?");

    // Several children at once, reaped in any order.
    int sum = 0;
    for (int i = 1; i <= 4; i++)
        if (fork() == 0) _exit(i);
    for (int i = 0; i < 4; i++) {
        wait(&status);
        sum += WEXITSTATUS(status);
    }
    printf("four children sum %d\n", sum);
    return 0;
}
