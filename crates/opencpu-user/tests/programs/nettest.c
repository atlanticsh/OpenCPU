/* The network beyond the guest: TCP and UDP to an echo server outside it.
 *
 * Usage: nettest ADDR PORT CLOSED. ADDR:PORT is a TCP and UDP echo server
 * (TCP echoes until end of file, then closes); nothing listens on
 * ADDR:CLOSED. Under qemu ADDR is 127.0.0.1; under OpenCPU it is 10.0.2.2,
 * the host as qemu's user-mode network names it. Addresses are not
 * printed, since they differ.
 */
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/socket.h>
#include <unistd.h>

static struct sockaddr_in server, closed;

static void check(const char *what, long r) {
    if (r < 0)
        printf("%s: -1 %s\n", what, strerror(errno));
    else
        printf("%s: %ld\n", what, r);
}

static int tcp(int flags) {
    return socket(AF_INET, SOCK_STREAM | flags, 0);
}

/* Reads until `want` bytes or end of file. */
static long read_all(int fd, char *buf, long want) {
    long got = 0;
    while (got < want) {
        long n = read(fd, buf + got, want - got);
        if (n <= 0)
            break;
        got += n;
    }
    return got;
}

static void blocking(void) {
    int fd = tcp(0);
    check("connect", connect(fd, (struct sockaddr *)&server, sizeof server));
    check("connect again", connect(fd, (struct sockaddr *)&server, sizeof server));

    struct sockaddr_in me, peer;
    socklen_t len = sizeof me;
    getsockname(fd, (struct sockaddr *)&me, &len);
    len = sizeof peer;
    check("getpeername", getpeername(fd, (struct sockaddr *)&peer, &len));
    printf("peer port matches: %d, family %d, local port set: %d\n",
           peer.sin_port == server.sin_port, peer.sin_family, me.sin_port != 0);

    int one = 1;
    check("TCP_NODELAY", setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one));

    check("send", send(fd, "hello", 5, 0));
    char buf[64] = {0};
    check("recv peek", recv(fd, buf, 2, MSG_PEEK));
    printf("peeked: %.2s\n", buf);
    check("read", read_all(fd, buf, 5));
    printf("echo: %.5s\n", buf);
    check("recv nothing", recv(fd, buf, sizeof buf, MSG_DONTWAIT));

    check("shutdown", shutdown(fd, SHUT_WR));
    check("read at eof", read(fd, buf, sizeof buf));
    close(fd);
}

static void refused(void) {
    int fd = tcp(0);
    check("connect closed", connect(fd, (struct sockaddr *)&closed, sizeof closed));
    close(fd);

    fd = tcp(SOCK_NONBLOCK);
    check("connect closed nonblock", connect(fd, (struct sockaddr *)&closed, sizeof closed));
    struct pollfd p = {fd, POLLOUT, 0};
    check("poll", poll(&p, 1, -1));
    printf("revents: out %d err %d hup %d\n", !!(p.revents & POLLOUT),
           !!(p.revents & POLLERR), !!(p.revents & POLLHUP));
    int err = -1;
    socklen_t len = sizeof err;
    check("SO_ERROR", getsockopt(fd, SOL_SOCKET, SO_ERROR, &err, &len));
    printf("error: %s\n", strerror(err));
    close(fd);
}

static void nonblocking(void) {
    int fd = tcp(SOCK_NONBLOCK);
    check("connect nonblock", connect(fd, (struct sockaddr *)&server, sizeof server));
    struct pollfd p = {fd, POLLOUT, 0};
    check("poll", poll(&p, 1, -1));
    printf("revents: out %d err %d\n", !!(p.revents & POLLOUT), !!(p.revents & POLLERR));
    int err = -1;
    socklen_t len = sizeof err;
    check("SO_ERROR", getsockopt(fd, SOL_SOCKET, SO_ERROR, &err, &len));
    printf("error: %d\n", err);
    check("connect done", connect(fd, (struct sockaddr *)&server, sizeof server));
    check("connect again", connect(fd, (struct sockaddr *)&server, sizeof server));

    char buf[64];
    check("read empty", read(fd, buf, sizeof buf));

    /* Edge-triggered epoll sees data that arrives after a read found none. */
    int ep = epoll_create1(0);
    struct epoll_event ev = {.events = EPOLLIN | EPOLLET, .data.u32 = 7};
    check("epoll_ctl", epoll_ctl(ep, EPOLL_CTL_ADD, fd, &ev));
    for (int round = 0; round < 2; round++) {
        check("write", write(fd, round ? "two" : "one", 3));
        struct epoll_event out;
        check("epoll_wait", epoll_wait(ep, &out, 1, -1));
        printf("event: in %d data %u\n", !!(out.events & EPOLLIN), out.data.u32);
        long got = 0;
        while (got < 3) {
            long n = read(fd, buf + got, 3 - got);
            if (n > 0) {
                got += n;
            } else {
                struct pollfd q = {fd, POLLIN, 0};
                poll(&q, 1, -1);
            }
        }
        printf("got: %.3s\n", buf);
        check("read drained", read(fd, buf, sizeof buf));
    }
    close(ep);

    /* A megabyte through the echo server, writing and reading as each can
     * go on: both directions fill up and wait. */
    enum { TOTAL = 1 << 20 };
    static char out[TOTAL], in[TOTAL];
    for (long i = 0; i < TOTAL; i++)
        out[i] = (char)(i * 7 + i / 251);
    long sent = 0, received = 0;
    while (received < TOTAL) {
        struct pollfd q = {fd, POLLIN | (sent < TOTAL ? POLLOUT : 0), 0};
        if (poll(&q, 1, -1) < 0)
            break;
        if (sent < TOTAL && (q.revents & POLLOUT)) {
            long n = write(fd, out + sent, TOTAL - sent);
            if (n > 0)
                sent += n;
        }
        if (q.revents & POLLIN) {
            long n = read(fd, in + received, TOTAL - received);
            if (n > 0)
                received += n;
            else if (n == 0)
                break;
        }
    }
    printf("megabyte: sent %ld received %ld same %d\n", sent, received,
           memcmp(out, in, TOTAL) == 0);
    close(fd);

    /* The same with blocking calls: a writer thread is not needed, since
     * the echo server reads as it writes; send in pieces small enough for
     * the socket buffers. */
    fd = tcp(0);
    connect(fd, (struct sockaddr *)&server, sizeof server);
    long ok = 1;
    for (int i = 0; i < 64; i++) {
        if (send(fd, out + i * 1024, 1024, 0) != 1024 ||
            read_all(fd, in, 1024) != 1024 || memcmp(in, out + i * 1024, 1024))
            ok = 0;
    }
    printf("blocking pieces: %ld\n", ok);
    close(fd);
}

static void udp(void) {
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    check("sendto", sendto(fd, "ping", 4, 0, (struct sockaddr *)&server, sizeof server));
    char buf[64] = {0};
    struct sockaddr_in from;
    socklen_t len = sizeof from;
    check("recvfrom", recvfrom(fd, buf, sizeof buf, 0, (struct sockaddr *)&from, &len));
    printf("datagram: %.4s from port matches: %d, family %d, len %u\n", buf,
           from.sin_port == server.sin_port, from.sin_family, len);

    struct sockaddr_in me;
    len = sizeof me;
    getsockname(fd, (struct sockaddr *)&me, &len);
    printf("local port set: %d\n", me.sin_port != 0);

    /* Cut short: the rest of the datagram is lost. */
    sendto(fd, "abcdefgh", 8, 0, (struct sockaddr *)&server, sizeof server);
    struct pollfd p = {fd, POLLIN, 0};
    check("poll", poll(&p, 1, -1));
    check("recv truncated", recv(fd, buf, 3, MSG_TRUNC));
    printf("start: %.3s\n", buf);
    check("recv nothing", recv(fd, buf, sizeof buf, MSG_DONTWAIT));

    check("connect", connect(fd, (struct sockaddr *)&server, sizeof server));
    check("send", send(fd, "pong", 4, 0));
    memset(buf, 0, sizeof buf);
    check("recv", recv(fd, buf, sizeof buf, 0));
    printf("datagram: %.4s\n", buf);
    close(fd);
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    if (argc < 4) {
        fprintf(stderr, "usage: nettest ADDR PORT CLOSED\n");
        return 2;
    }
    server.sin_family = closed.sin_family = AF_INET;
    inet_pton(AF_INET, argv[1], &server.sin_addr);
    closed.sin_addr = server.sin_addr;
    server.sin_port = htons(atoi(argv[2]));
    closed.sin_port = htons(atoi(argv[3]));

    blocking();
    refused();
    nonblocking();
    udp();
    return 0;
}
