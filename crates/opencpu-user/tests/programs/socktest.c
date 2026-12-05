// Local networking: Unix stream and datagram sockets (paths and the
// abstract namespace), passing descriptors (SCM_RIGHTS), peer credentials,
// and TCP and UDP over loopback (IPv4 and IPv6). Prints results that do not
// depend on the machine: ports are compared, not printed, and paths live in
// the current directory (run it in an empty one).
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>

static const char *err(long r) { return r < 0 ? strerror(errno) : "ok"; }

static socklen_t unix_addr(struct sockaddr_un *a, const char *path, int abstract) {
    memset(a, 0, sizeof *a);
    a->sun_family = AF_UNIX;
    if (abstract) {
        memcpy(a->sun_path + 1, path, strlen(path));
        return offsetof(struct sockaddr_un, sun_path) + 1 + strlen(path);
    }
    strcpy(a->sun_path, path);
    return sizeof *a;
}

static void in4(struct sockaddr_in *a, const char *ip, int port) {
    memset(a, 0, sizeof *a);
    a->sin_family = AF_INET;
    a->sin_port = htons(port);
    inet_pton(AF_INET, ip, &a->sin_addr);
}

static int port_of(int fd, int peer) {
    struct sockaddr_storage s;
    socklen_t len = sizeof s;
    if ((peer ? getpeername : getsockname)(fd, (struct sockaddr *)&s, &len) < 0) return -1;
    return s.ss_family == AF_INET ? ntohs(((struct sockaddr_in *)&s)->sin_port)
                                  : ntohs(((struct sockaddr_in6 *)&s)->sin6_port);
}

static void show_name(const char *what, int fd, int peer) {
    struct sockaddr_un a;
    socklen_t len = sizeof a;
    memset(&a, 0, sizeof a);
    if ((peer ? getpeername : getsockname)(fd, (struct sockaddr *)&a, &len) < 0) {
        printf("%s: %s\n", what, strerror(errno));
        return;
    }
    if (len <= offsetof(struct sockaddr_un, sun_path))
        printf("%s: unnamed (len %u)\n", what, len);
    else if (a.sun_path[0] == 0)
        printf("%s: abstract @%.*s (len %u)\n", what,
               (int)(len - offsetof(struct sockaddr_un, sun_path) - 1), a.sun_path + 1, len);
    else
        printf("%s: %s (len %u)\n", what, a.sun_path, len);
}

static void unix_stream(void) {
    struct sockaddr_un a;
    socklen_t alen = unix_addr(&a, "srv.sock", 0);
    int srv = socket(AF_UNIX, SOCK_STREAM, 0);
    printf("listen before bind: %s\n", err(listen(srv, 4)));
    printf("bind: %s\n", err(bind(srv, (struct sockaddr *)&a, alen)));
    struct stat st;
    stat("srv.sock", &st);
    printf("socket file: %s\n", S_ISSOCK(st.st_mode) ? "S_IFSOCK" : "other");
    int again = socket(AF_UNIX, SOCK_STREAM, 0);
    printf("bind again: %s\n", err(bind(again, (struct sockaddr *)&a, alen)));
    close(again);

    int early = socket(AF_UNIX, SOCK_STREAM, 0);
    printf("connect before listen: %s\n", err(connect(early, (struct sockaddr *)&a, alen)));
    close(early);
    printf("listen: %s\n", err(listen(srv, 4)));

    int cli = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    printf("connect: %s\n", err(connect(cli, (struct sockaddr *)&a, alen)));
    struct pollfd pf = {.fd = srv, .events = POLLIN};
    printf("listener readable: %d\n", poll(&pf, 1, 0));
    int conn = accept4(srv, NULL, NULL, SOCK_NONBLOCK);
    printf("accept4: %s, nonblocking %d\n", err(conn), (fcntl(conn, F_GETFL) & O_NONBLOCK) != 0);
    fcntl(srv, F_SETFL, O_NONBLOCK);
    printf("accept again: %s\n", err(accept(srv, NULL, NULL)));
    fcntl(srv, F_SETFL, 0);
    show_name("server name", srv, 0);
    show_name("client peer", cli, 1);
    show_name("client name", cli, 0);
    show_name("accepted peer", conn, 1);

    char buf[64];
    send(cli, "ping", 4, 0);
    ssize_t n = recv(conn, buf, sizeof buf, 0);
    printf("server got %zd: %.*s\n", n, (int)n, buf);
    write(conn, "pong!", 5);
    n = read(cli, buf, sizeof buf);
    printf("client got %zd: %.*s\n", n, (int)n, buf);
    printf("empty nonblocking read: %s\n", err(read(conn, buf, sizeof buf)));

    struct ucred cred;
    socklen_t clen = sizeof cred;
    getsockopt(conn, SOL_SOCKET, SO_PEERCRED, &cred, &clen);
    printf("peer credentials: pid ok %d uid ok %d\n", cred.pid == getpid(), cred.uid == getuid());
    int type, acc;
    socklen_t ilen = sizeof type;
    getsockopt(srv, SOL_SOCKET, SO_TYPE, &type, &ilen);
    getsockopt(srv, SOL_SOCKET, SO_ACCEPTCONN, &acc, &ilen);
    printf("SO_TYPE %d SO_ACCEPTCONN %d\n", type, acc);

    shutdown(cli, SHUT_WR);
    fcntl(conn, F_SETFL, 0);
    printf("after shutdown: read %zd\n", read(conn, buf, sizeof buf));
    close(cli);
    close(conn);

    // A child connects; the parent accepts after it.
    fflush(stdout);
    pid_t pid = fork();
    if (pid == 0) {
        int c = socket(AF_UNIX, SOCK_STREAM, 0);
        connect(c, (struct sockaddr *)&a, alen);
        char m[32];
        int len = snprintf(m, sizeof m, "hello from the child");
        write(c, m, len);
        _exit(0);
    }
    conn = accept(srv, NULL, NULL);
    n = read(conn, buf, sizeof buf);
    printf("from child: %.*s\n", (int)n, buf);
    waitpid(pid, NULL, 0);
    printf("child gone: read %zd\n", read(conn, buf, sizeof buf));
    close(conn);
    close(srv);
    printf("connect after close: %s\n",
           err(connect(socket(AF_UNIX, SOCK_STREAM, 0), (struct sockaddr *)&a, alen)));
    unlink("srv.sock");
    printf("connect after unlink: %s\n",
           err(connect(socket(AF_UNIX, SOCK_STREAM, 0), (struct sockaddr *)&a, alen)));
}

static void abstract_names(void) {
    struct sockaddr_un a;
    socklen_t alen = unix_addr(&a, "opencpu-test", 1);
    int srv = socket(AF_UNIX, SOCK_STREAM, 0);
    printf("abstract bind: %s\n", err(bind(srv, (struct sockaddr *)&a, alen)));
    listen(srv, 1);
    show_name("abstract name", srv, 0);
    int cli = socket(AF_UNIX, SOCK_STREAM, 0);
    printf("abstract connect: %s\n", err(connect(cli, (struct sockaddr *)&a, alen)));
    close(cli);
    close(srv);
    printf("abstract connect after close: %s\n",
           err(connect(socket(AF_UNIX, SOCK_STREAM, 0), (struct sockaddr *)&a, alen)));
}

static void unix_dgram(void) {
    struct sockaddr_un a, b, from;
    socklen_t alen = unix_addr(&a, "a.sock", 0), blen = unix_addr(&b, "b.sock", 0);
    int sa = socket(AF_UNIX, SOCK_DGRAM, 0), sb = socket(AF_UNIX, SOCK_DGRAM, 0);
    bind(sa, (struct sockaddr *)&a, alen);
    bind(sb, (struct sockaddr *)&b, blen);
    printf("send unconnected: %s\n", err(send(sa, "x", 1, 0)));
    sendto(sa, "first", 5, 0, (struct sockaddr *)&b, blen);
    sendto(sa, "second message", 14, 0, (struct sockaddr *)&b, blen);
    char buf[64];
    socklen_t flen = sizeof from;
    ssize_t n = recvfrom(sb, buf, sizeof buf, 0, (struct sockaddr *)&from, &flen);
    printf("dgram 1: %zd %.*s from %s\n", n, (int)n, buf, from.sun_path);
    // A short buffer cuts the message; the rest is gone.
    struct iovec iov = {buf, 6};
    struct msghdr mh = {.msg_iov = &iov, .msg_iovlen = 1};
    n = recvmsg(sb, &mh, 0);
    printf("dgram 2: %zd %.*s, truncated %d\n", n, (int)n, buf, (mh.msg_flags & MSG_TRUNC) != 0);
    printf("queue empty: %s\n", err(recv(sb, buf, sizeof buf, MSG_DONTWAIT)));
    connect(sa, (struct sockaddr *)&b, blen);
    send(sa, "connected", 9, 0);
    n = recv(sb, buf, sizeof buf, 0);
    printf("connected dgram: %.*s\n", (int)n, buf);
    struct pollfd pf = {.fd = sb, .events = POLLIN | POLLOUT};
    poll(&pf, 1, 0);
    printf("idle dgram poll: in %d out %d\n", (pf.revents & POLLIN) != 0,
           (pf.revents & POLLOUT) != 0);
    close(sa);
    close(sb);
    unlink("a.sock");
    unlink("b.sock");
}

static void pass_descriptors(void) {
    int sv[2], pipefd[2];
    socketpair(AF_UNIX, SOCK_STREAM, 0, sv);
    pipe(pipefd);
    write(pipefd[1], "through the socket", 18);
    close(pipefd[1]);

    char cbuf[CMSG_SPACE(sizeof(int))];
    memset(cbuf, 0, sizeof cbuf);
    struct iovec iov = {"F", 1};
    struct msghdr mh = {.msg_iov = &iov, .msg_iovlen = 1, .msg_control = cbuf,
                        .msg_controllen = sizeof cbuf};
    struct cmsghdr *c = CMSG_FIRSTHDR(&mh);
    c->cmsg_level = SOL_SOCKET;
    c->cmsg_type = SCM_RIGHTS;
    c->cmsg_len = CMSG_LEN(sizeof(int));
    memcpy(CMSG_DATA(c), &pipefd[0], sizeof(int));
    printf("sendmsg with a descriptor: %zd\n", sendmsg(sv[0], &mh, 0));
    close(pipefd[0]);
    send(sv[0], "plain", 5, 0);

    fflush(stdout);
    pid_t pid = fork();
    if (pid == 0) {
        char data[8], ctl[CMSG_SPACE(sizeof(int))];
        struct iovec v = {data, sizeof data};
        struct msghdr m = {.msg_iov = &v, .msg_iovlen = 1, .msg_control = ctl,
                           .msg_controllen = sizeof ctl};
        ssize_t n = recvmsg(sv[1], &m, MSG_CMSG_CLOEXEC);
        struct cmsghdr *h = CMSG_FIRSTHDR(&m);
        int fd = -1;
        if (h && h->cmsg_type == SCM_RIGHTS) memcpy(&fd, CMSG_DATA(h), sizeof fd);
        char text[32];
        ssize_t got = fd >= 0 ? read(fd, text, sizeof text) : -1;
        printf("child: %zd byte(s) '%.*s', a descriptor %d, cloexec %d, read '%.*s'\n", n,
               (int)n, data, fd >= 0, fd >= 0 && (fcntl(fd, F_GETFD) & FD_CLOEXEC) != 0,
               (int)(got > 0 ? got : 0), text);
        // The next message carries no descriptor, and is not merged.
        m.msg_controllen = sizeof ctl;
        n = recvmsg(sv[1], &m, 0);
        printf("child: then '%.*s', controllen %zu\n", (int)n, data, (size_t)m.msg_controllen);
        fflush(stdout);
        _exit(0);
    }
    waitpid(pid, NULL, 0);
    close(sv[0]);
    close(sv[1]);
}

static void tcp(void) {
    int srv = socket(AF_INET, SOCK_STREAM, 0);
    int one = 1, v = 0;
    socklen_t vl = sizeof v;
    setsockopt(srv, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    getsockopt(srv, SOL_SOCKET, SO_REUSEADDR, &v, &vl);
    printf("SO_REUSEADDR: %d\n", v);
    struct sockaddr_in a;
    in4(&a, "127.0.0.1", 0);
    printf("tcp bind port 0: %s\n", err(bind(srv, (struct sockaddr *)&a, sizeof a)));
    int port = port_of(srv, 0);
    printf("ephemeral port chosen: %d\n", port > 0);
    listen(srv, 8);

    int dup_srv = socket(AF_INET, SOCK_STREAM, 0);
    in4(&a, "127.0.0.1", port);
    printf("bind same port: %s\n", err(bind(dup_srv, (struct sockaddr *)&a, sizeof a)));
    close(dup_srv);
    int far = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in nowhere;
    in4(&nowhere, "192.0.2.1", 0);
    printf("bind non-local address: %s\n",
           err(bind(far, (struct sockaddr *)&nowhere, sizeof nowhere)));
    close(far);

    int cli = socket(AF_INET, SOCK_STREAM, 0);
    printf("tcp connect: %s\n", err(connect(cli, (struct sockaddr *)&a, sizeof a)));
    struct sockaddr_in peer;
    socklen_t plen = sizeof peer;
    int conn = accept(srv, (struct sockaddr *)&peer, &plen);
    char ip[32];
    inet_ntop(AF_INET, &peer.sin_addr, ip, sizeof ip);
    printf("accepted from %s, ports match %d, peer port matches %d\n", ip,
           ntohs(peer.sin_port) == port_of(cli, 0), port_of(cli, 1) == port);
    setsockopt(cli, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one);
    v = 0;
    getsockopt(cli, IPPROTO_TCP, TCP_NODELAY, &v, &vl);
    printf("TCP_NODELAY: %d\n", v);

    char big[200000], buf[256];
    memset(big, 'z', sizeof big);
    fflush(stdout);
    pid_t pid = fork();
    if (pid == 0) {
        // Writes more than the buffers hold: blocks until the reader drains.
        ssize_t w = write(cli, big, sizeof big);
        printf("big write: %zd\n", w);
        fflush(stdout);
        _exit(0);
    }
    size_t total = 0;
    ssize_t n;
    while (total < sizeof big && (n = read(conn, buf, sizeof buf)) > 0) total += n;
    waitpid(pid, NULL, 0);
    printf("read back %zu bytes\n", total);
    shutdown(cli, SHUT_WR);
    printf("eof after shutdown: %zd\n", read(conn, buf, sizeof buf));
    printf("still writable the other way: %zd\n", write(conn, "ok", 2));
    close(conn);
    close(cli);
    close(srv);
    int late = socket(AF_INET, SOCK_STREAM, 0);
    printf("connect to closed port: %s\n", err(connect(late, (struct sockaddr *)&a, sizeof a)));
    close(late);
}

static void tcp_nonblocking(void) {
    int srv = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
    struct sockaddr_in a;
    in4(&a, "127.0.0.1", 0);
    bind(srv, (struct sockaddr *)&a, sizeof a);
    listen(srv, 8);
    in4(&a, "127.0.0.1", port_of(srv, 0));
    int ep = epoll_create1(0);
    struct epoll_event ev = {.events = EPOLLIN, .data.fd = srv};
    epoll_ctl(ep, EPOLL_CTL_ADD, srv, &ev);
    printf("accept with nobody: %s\n", err(accept(srv, NULL, NULL)));
    int cli = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
    int r = connect(cli, (struct sockaddr *)&a, sizeof a);
    printf("nonblocking connect: %s\n", r == 0 ? "done" : strerror(errno));
    struct pollfd pf = {.fd = cli, .events = POLLOUT};
    printf("connected (writable): %d\n", poll(&pf, 1, 1000) == 1 && (pf.revents & POLLOUT));
    int e = -1;
    socklen_t el = sizeof e;
    getsockopt(cli, SOL_SOCKET, SO_ERROR, &e, &el);
    printf("SO_ERROR: %d\n", e);
    struct epoll_event out;
    printf("epoll on listener: %d\n", epoll_wait(ep, &out, 1, 1000));
    int conn = accept(srv, NULL, NULL);
    send(cli, "x", 1, 0);
    pf = (struct pollfd){.fd = conn, .events = POLLIN};
    printf("data readable: %d\n", poll(&pf, 1, 1000));
    close(cli);
    pf.events = POLLIN | POLLRDHUP;
    poll(&pf, 1, 1000);
    char c;
    recv(conn, &c, 1, 0);
    printf("peer closed: rdhup %d, then read %zd\n", (pf.revents & POLLRDHUP) != 0,
           recv(conn, &c, 1, 0));
    close(conn);
    close(srv);
    close(ep);
}

static void udp(void) {
    int a = socket(AF_INET, SOCK_DGRAM, 0), b = socket(AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_in sa, sb, from;
    in4(&sa, "127.0.0.1", 0);
    bind(a, (struct sockaddr *)&sa, sizeof sa);
    bind(b, (struct sockaddr *)&sa, sizeof sa);
    in4(&sb, "127.0.0.1", port_of(b, 0));
    sendto(a, "one", 3, 0, (struct sockaddr *)&sb, sizeof sb);
    sendto(a, "two!", 4, 0, (struct sockaddr *)&sb, sizeof sb);
    char buf[64];
    socklen_t fl = sizeof from;
    ssize_t n = recvfrom(b, buf, sizeof buf, 0, (struct sockaddr *)&from, &fl);
    printf("udp: %.*s, from the sender's port %d\n", (int)n, buf,
           ntohs(from.sin_port) == port_of(a, 0));
    n = recv(b, buf, 2, MSG_TRUNC);
    printf("udp truncated: %zd\n", n);
    connect(b, (struct sockaddr *)&from, fl);
    send(b, "back", 4, 0);
    n = recv(a, buf, sizeof buf, 0);
    printf("udp reply: %.*s\n", (int)n, buf);
    close(a);
    close(b);
}

static void ipv6(void) {
    int srv = socket(AF_INET6, SOCK_STREAM, 0);
    struct sockaddr_in6 a = {.sin6_family = AF_INET6, .sin6_addr = IN6ADDR_LOOPBACK_INIT};
    printf("ipv6 bind: %s\n", err(bind(srv, (struct sockaddr *)&a, sizeof a)));
    listen(srv, 1);
    a.sin6_port = htons(port_of(srv, 0));
    int cli = socket(AF_INET6, SOCK_STREAM, 0);
    printf("ipv6 connect: %s\n", err(connect(cli, (struct sockaddr *)&a, sizeof a)));
    struct sockaddr_in6 peer;
    socklen_t pl = sizeof peer;
    int conn = accept(srv, (struct sockaddr *)&peer, &pl);
    char ip[64];
    inet_ntop(AF_INET6, &peer.sin6_addr, ip, sizeof ip);
    printf("ipv6 peer %s, len %u\n", ip, pl);
    close(conn);
    close(cli);
    close(srv);
}

int main(void) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    printf("unsupported family: %s\n", err(socket(9999, SOCK_STREAM, 0)));
    unix_stream();
    abstract_names();
    unix_dgram();
    pass_descriptors();
    tcp();
    tcp_nonblocking();
    udp();
    ipv6();
    return 0;
}
