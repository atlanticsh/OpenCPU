// Event I/O and timers: eventfd, timerfd, signalfd, epoll (level, edge,
// one-shot, nested), poll, select, O_NONBLOCK, socketpair, setitimer,
// POSIX timers and sigtimedwait. Prints one line per check, nothing that
// depends on exact timing; the expected output comes from qemu-riscv64.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/select.h>
#include <sys/signalfd.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <sys/timerfd.h>
#include <time.h>
#include <unistd.h>

static const char *err(long r) { return r < 0 ? strerror(errno) : "ok"; }

static int epoll_count(int ep, int timeout_ms, struct epoll_event *out) {
    struct epoll_event ev[8];
    int n = epoll_wait(ep, ev, 8, timeout_ms);
    if (out && n > 0) *out = ev[0];
    return n;
}

static volatile sig_atomic_t alarms;
static void on_alarm(int sig) {
    (void)sig;
    alarms++;
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    uint64_t v;

    // eventfd: a counter, or a semaphore.
    int efd = eventfd(0, EFD_NONBLOCK);
    v = 3;
    write(efd, &v, 8);
    v = 4;
    write(efd, &v, 8);
    read(efd, &v, 8);
    printf("eventfd: %llu, then %s\n", (unsigned long long)v, err(read(efd, &v, 8)));
    int sem = eventfd(2, EFD_SEMAPHORE | EFD_NONBLOCK);
    uint64_t a = 0, b = 0;
    read(sem, &a, 8);
    read(sem, &b, 8);
    printf("semaphore: %llu %llu, then %s\n", (unsigned long long)a, (unsigned long long)b,
           err(read(sem, &v, 8)));
    printf("short read: %s\n", err(read(efd, &v, 4)));

    // timerfd: a blocking read waits for the expiry.
    int tfd = timerfd_create(CLOCK_MONOTONIC, 0);
    struct itimerspec its = {{0, 0}, {0, 20000000}};
    timerfd_settime(tfd, 0, &its, NULL);
    read(tfd, &v, 8);
    printf("one-shot timerfd: %llu expiration\n", (unsigned long long)v);
    struct itimerspec cur;
    timerfd_gettime(tfd, &cur);
    printf("disarmed after: %d\n", cur.it_value.tv_sec == 0 && cur.it_value.tv_nsec == 0);
    struct itimerspec periodic = {{0, 10000000}, {0, 10000000}};
    timerfd_settime(tfd, 0, &periodic, NULL);
    struct timespec nap = {0, 55000000};
    nanosleep(&nap, NULL);
    read(tfd, &v, 8);
    printf("periodic timerfd: at least 5 expirations: %d\n", v >= 5);
    timerfd_gettime(tfd, &cur);
    printf("still armed: %d, interval %ld ms\n", cur.it_value.tv_sec != 0 || cur.it_value.tv_nsec != 0,
           cur.it_interval.tv_nsec / 1000000);
    struct itimerspec off = {{0, 0}, {0, 0}};
    timerfd_settime(tfd, 0, &off, NULL);
    int ntfd = timerfd_create(CLOCK_REALTIME, TFD_NONBLOCK);
    printf("unarmed nonblocking timerfd: %s\n", err(read(ntfd, &v, 8)));
    struct timespec now;
    clock_gettime(CLOCK_REALTIME, &now);
    struct itimerspec abs = {{0, 0}, {now.tv_sec, now.tv_nsec}};
    abs.it_value.tv_nsec += 15000000;
    if (abs.it_value.tv_nsec >= 1000000000) {
        abs.it_value.tv_sec++;
        abs.it_value.tv_nsec -= 1000000000;
    }
    timerfd_settime(ntfd, TFD_TIMER_ABSTIME, &abs, NULL);
    struct pollfd tp = {ntfd, POLLIN, 0};
    int pr = poll(&tp, 1, 5000);
    printf("absolute realtime timerfd via poll: %d %s\n", pr, tp.revents == POLLIN ? "POLLIN" : "?");

    // epoll: level-triggered, edge-triggered, one-shot.
    int fds[2];
    pipe(fds);
    int ep = epoll_create1(EPOLL_CLOEXEC);
    struct epoll_event ev = {.events = EPOLLIN, .data.u64 = 1234};
    epoll_ctl(ep, EPOLL_CTL_ADD, fds[0], &ev);
    printf("epoll empty: %d\n", epoll_count(ep, 0, NULL));
    write(fds[1], "ab", 2);
    struct epoll_event got;
    int n = epoll_count(ep, -1, &got);
    printf("epoll level: %d event, data %llu, IN %d, again %d\n", n, (unsigned long long)got.data.u64,
           !!(got.events & EPOLLIN), epoll_count(ep, 0, NULL));
    printf("add twice: %s\n", err(epoll_ctl(ep, EPOLL_CTL_ADD, fds[0], &ev)));
    ev.events = EPOLLIN | EPOLLET;
    epoll_ctl(ep, EPOLL_CTL_MOD, fds[0], &ev);
    int e1 = epoll_count(ep, 0, NULL), e2 = epoll_count(ep, 0, NULL);
    write(fds[1], "c", 1);
    int e3 = epoll_count(ep, 0, NULL);
    printf("epoll edge: %d %d, after new data %d\n", e1, e2, e3);
    ev.events = EPOLLIN | EPOLLONESHOT;
    epoll_ctl(ep, EPOLL_CTL_MOD, fds[0], &ev);
    int o1 = epoll_count(ep, 0, NULL), o2 = epoll_count(ep, 0, NULL);
    epoll_ctl(ep, EPOLL_CTL_MOD, fds[0], &ev);
    printf("epoll one-shot: %d %d, rearmed %d\n", o1, o2, epoll_count(ep, 0, NULL));
    char buf[64];
    read(fds[0], buf, sizeof buf);
    close(fds[1]);
    ev.events = EPOLLIN;
    epoll_ctl(ep, EPOLL_CTL_MOD, fds[0], &ev);
    epoll_count(ep, 0, &got);
    printf("writer closed: HUP %d\n", !!(got.events & EPOLLHUP));
    printf("delete: %s, delete again: %s\n", err(epoll_ctl(ep, EPOLL_CTL_DEL, fds[0], NULL)),
           err(epoll_ctl(ep, EPOLL_CTL_DEL, fds[0], NULL)));
    int file = open("/proc/self/maps", O_RDONLY);
    printf("regular file: %s\n", err(epoll_ctl(ep, EPOLL_CTL_ADD, file, &ev)));
    close(file);
    close(fds[0]);

    // A timerfd and an eventfd in one epoll; a blocking wait wakes on the
    // timer.
    timerfd_settime(tfd, 0, &its, NULL);
    ev.events = EPOLLIN;
    ev.data.u64 = 7;
    epoll_ctl(ep, EPOLL_CTL_ADD, tfd, &ev);
    ev.data.u64 = 8;
    epoll_ctl(ep, EPOLL_CTL_ADD, sem, &ev);
    n = epoll_count(ep, -1, &got);
    printf("epoll wakes on the timer: %d event, data %llu\n", n, (unsigned long long)got.data.u64);
    read(tfd, &v, 8);
    v = 1;
    write(sem, &v, 8);
    n = epoll_count(ep, 0, &got);
    printf("then the eventfd: %d event, data %llu\n", n, (unsigned long long)got.data.u64);
    printf("level-triggered eventfd stays ready: %d\n", epoll_count(ep, 30, NULL));

    // Nested: an epoll is readable when it has events.
    int outer = epoll_create1(0);
    ev.data.u64 = 9;
    epoll_ctl(outer, EPOLL_CTL_ADD, ep, &ev);
    n = epoll_count(outer, 0, &got);
    printf("nested epoll: %d event, data %llu\n", n, (unsigned long long)got.data.u64);
    printf("loop: %s\n", err(epoll_ctl(ep, EPOLL_CTL_ADD, outer, &ev)));
    read(sem, &v, 8);
    printf("nested, nothing inside: %d\n", epoll_count(outer, 0, NULL));

    // poll and select.
    pipe(fds);
    struct pollfd pf[2] = {{fds[0], POLLIN, 0}, {fds[1], POLLOUT, 0}};
    n = poll(pf, 2, 0);
    printf("poll: %d ready, read end %d, write end %d\n", n, pf[0].revents, pf[1].revents);
    fd_set rd, wr;
    FD_ZERO(&rd);
    FD_ZERO(&wr);
    FD_SET(fds[0], &rd);
    struct timeval tv = {0, 10000};
    n = select(fds[0] + 1, &rd, NULL, NULL, &tv);
    printf("select timeout: %d\n", n);
    write(fds[1], "x", 1);
    FD_SET(fds[0], &rd);
    FD_SET(fds[1], &wr);
    n = select(fds[1] + 1, &rd, &wr, NULL, NULL);
    printf("select: %d, readable %d, writable %d\n", n, FD_ISSET(fds[0], &rd), FD_ISSET(fds[1], &wr));

    // O_NONBLOCK through fcntl.
    read(fds[0], buf, 1);
    fcntl(fds[0], F_SETFL, fcntl(fds[0], F_GETFL) | O_NONBLOCK);
    printf("nonblocking empty pipe: %s\n", err(read(fds[0], buf, 1)));
    close(fds[0]);
    close(fds[1]);

    // socketpair.
    int sv[2];
    printf("socketpair: %s\n", err(socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, sv)));
    send(sv[0], "ping", 4, 0);
    memset(buf, 0, sizeof buf);
    recv(sv[1], buf, 2, MSG_PEEK);
    printf("peek: %s\n", buf);
    memset(buf, 0, sizeof buf);
    recv(sv[1], buf, sizeof buf, 0);
    write(sv[1], "pong", 4);
    char back[8] = {0};
    read(sv[0], back, sizeof back);
    printf("exchange: %s %s\n", buf, back);
    printf("empty, MSG_DONTWAIT: %s\n", err(recv(sv[1], buf, 1, MSG_DONTWAIT)));
    int type;
    socklen_t len = sizeof type;
    getsockopt(sv[0], SOL_SOCKET, SO_TYPE, &type, &len);
    printf("SO_TYPE stream: %d\n", type == SOCK_STREAM);
    ev.events = EPOLLIN | EPOLLRDHUP;
    ev.data.u64 = 11;
    epoll_ctl(ep, EPOLL_CTL_ADD, sv[1], &ev);
    shutdown(sv[0], SHUT_WR);
    n = epoll_count(ep, 0, &got);
    printf("peer shut down: %d event, RDHUP %d, read %zd\n", n, !!(got.events & EPOLLRDHUP),
           read(sv[1], buf, sizeof buf));
    close(sv[0]);
    signal(SIGPIPE, SIG_IGN);
    printf("send to a closed peer: %s\n", err(send(sv[1], "x", 1, MSG_NOSIGNAL)));
    close(sv[1]);

    // signalfd: blocked signals, read as data.
    sigset_t mask;
    sigemptyset(&mask);
    sigaddset(&mask, SIGUSR1);
    sigprocmask(SIG_BLOCK, &mask, NULL);
    int sfd = signalfd(-1, &mask, SFD_NONBLOCK);
    struct signalfd_siginfo si;
    printf("signalfd empty: %s, short buffer: %s\n", err(read(sfd, &si, sizeof si)),
           err(read(sfd, buf, sizeof buf)));
    raise(SIGUSR1);
    struct pollfd sp = {sfd, POLLIN, 0};
    poll(&sp, 1, 0);
    read(sfd, &si, sizeof si);
    printf("signalfd: POLLIN %d, signal %u\n", !!(sp.revents & POLLIN), si.ssi_signo);

    // sigtimedwait.
    struct timespec short_wait = {0, 10000000};
    printf("sigtimedwait timeout: %s\n", err(sigtimedwait(&mask, NULL, &short_wait)));
    raise(SIGUSR1);
    printf("sigtimedwait: %d\n", sigtimedwait(&mask, NULL, &short_wait));

    // setitimer (what alarm uses), with a handler.
    signal(SIGALRM, on_alarm);
    struct itimerval it = {{0, 10000}, {0, 10000}};
    setitimer(ITIMER_REAL, &it, NULL);
    while (alarms < 3) pause();
    struct itimerval left;
    getitimer(ITIMER_REAL, &left);
    printf("setitimer: %d alarms, still armed %d\n", alarms >= 3,
           left.it_value.tv_sec != 0 || left.it_value.tv_usec != 0);
    struct itimerval stop = {{0, 0}, {0, 0}};
    setitimer(ITIMER_REAL, &stop, NULL);
    getitimer(ITIMER_REAL, &left);
    printf("stopped: %d\n", left.it_value.tv_sec == 0 && left.it_value.tv_usec == 0);

    // POSIX timer, received with sigtimedwait.
    sigaddset(&mask, SIGUSR2);
    sigprocmask(SIG_BLOCK, &mask, NULL);
    struct sigevent sev = {0};
    sev.sigev_notify = SIGEV_SIGNAL;
    sev.sigev_signo = SIGUSR2;
    timer_t timer;
    printf("timer_create: %s\n", err(timer_create(CLOCK_MONOTONIC, &sev, &timer)));
    struct itimerspec ts = {{0, 0}, {0, 20000000}};
    timer_settime(timer, 0, &ts, NULL);
    struct timespec long_wait = {5, 0};
    printf("POSIX timer signal: %d\n", sigtimedwait(&mask, NULL, &long_wait));
    timer_gettime(timer, &cur);
    printf("one-shot done: %d\n", cur.it_value.tv_sec == 0 && cur.it_value.tv_nsec == 0);
    printf("timer_delete: %s\n", err(timer_delete(timer)));
    return 0;
}
