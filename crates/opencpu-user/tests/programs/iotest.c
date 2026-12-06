// Moving data and watching files, in an empty directory: sendfile,
// copy_file_range, splice and tee, preadv/pwritev (and the v2 calls),
// inotify (a directory and a file: create, open, modify, attributes,
// close, moves with their cookie, delete, the watch going away, read
// sizes, poll, FIONREAD), fcntl record locks between processes (F_GETLK,
// F_SETLK, F_SETLKW waiting, release on close, open file description
// locks) and statfs.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/inotify.h>
#include <sys/ioctl.h>
#include <sys/sendfile.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>

static const char *err(long r) {
    return r >= 0 ? "ok" : strerror(errno);
}

static void put(const char *path, const char *text) {
    int fd = open(path, O_CREAT | O_WRONLY | O_TRUNC, 0644);
    write(fd, text, strlen(text));
    close(fd);
}

static void show(const char *path) {
    char buf[128] = {0};
    int fd = open(path, O_RDONLY);
    read(fd, buf, sizeof buf - 1);
    close(fd);
    printf("%s: \"%s\"\n", path, buf);
}

// ---- Copies -----------------------------------------------------------------

static void copies(void) {
    put("src", "0123456789abcdefghij");
    int in = open("src", O_RDONLY);
    int out = open("dst", O_CREAT | O_WRONLY | O_TRUNC, 0644);
    printf("sendfile 5: %zd\n", sendfile(out, in, NULL, 5));
    off_t off = 10;
    printf("sendfile 4 from offset 10: %zd, offset now %ld\n", sendfile(out, in, &off, 4),
           (long)off);
    printf("file position after: %ld\n", (long)lseek(in, 0, SEEK_CUR));
    printf("sendfile past the end: %zd\n", sendfile(out, in, &(off_t){100}, 4));
    close(out);
    show("dst");

    int p[2];
    pipe(p);
    printf("sendfile into a pipe: %zd\n", sendfile(p[1], in, &(off_t){0}, 8));
    char buf[64] = {0};
    read(p[0], buf, sizeof buf);
    printf("pipe got \"%s\"\n", buf);
    printf("sendfile from a pipe: %s\n", err(sendfile(out, p[0], NULL, 1)));

    out = open("copy", O_CREAT | O_RDWR | O_TRUNC, 0644);
    loff_t a = 2, b = 0;
    printf("copy_file_range 6: %zd, offsets %ld %ld\n", copy_file_range(in, &a, out, &b, 6, 0),
           (long)a, (long)b);
    printf("copy_file_range with flags: %s\n", err(copy_file_range(in, NULL, out, NULL, 1, 1)));
    printf("copy_file_range at the end: %zd\n",
           copy_file_range(in, &(loff_t){20}, out, NULL, 5, 0));
    printf("copy_file_range to a pipe: %s\n", err(copy_file_range(in, NULL, p[1], NULL, 1, 0)));
    close(out);
    show("copy");

    // splice: one end must be a pipe.
    lseek(in, 0, SEEK_SET);
    printf("splice file -> pipe: %zd\n", splice(in, NULL, p[1], NULL, 7, 0));
    out = open("spliced", O_CREAT | O_WRONLY | O_TRUNC, 0644);
    loff_t at = 3;
    printf("splice pipe -> file at 3: %zd\n", splice(p[0], NULL, out, &at, 100, 0));
    printf("splice file -> file: %s\n", err(splice(in, NULL, out, NULL, 1, 0)));
    printf("splice with an offset on the pipe: %s\n", err(splice(in, NULL, p[1], &at, 1, 0)));
    close(out);
    int fd = open("spliced", O_RDONLY);
    memset(buf, 0, sizeof buf);
    ssize_t n = read(fd, buf, sizeof buf);
    close(fd);
    printf("spliced: %zd bytes, \"%s\" from byte 3\n", n, buf + 3);
    printf("splice from an empty pipe, non-blocking: %s\n",
           err(splice(p[0], NULL, out, NULL, 1, SPLICE_F_NONBLOCK)));

    int q[2];
    pipe(q);
    write(p[1], "tee me", 6);
    printf("tee: %zd\n", tee(p[0], q[1], 100, 0));
    memset(buf, 0, sizeof buf);
    read(q[0], buf, sizeof buf);
    printf("tee copy: \"%s\"", buf);
    memset(buf, 0, sizeof buf);
    read(p[0], buf, sizeof buf);
    printf(", original still there: \"%s\"\n", buf);
    printf("tee with a file: %s\n", err(tee(in, q[1], 1, 0)));
    close(in);
    close(p[0]);
    close(p[1]);
    close(q[0]);
    close(q[1]);

    fd = open("vec", O_CREAT | O_RDWR | O_TRUNC, 0644);
    struct iovec w[2] = {{"hello ", 6}, {"world", 5}};
    printf("pwritev at 4: %zd, position %ld\n", pwritev(fd, w, 2, 4), (long)lseek(fd, 0, SEEK_CUR));
    char x[5] = {0}, y[8] = {0};
    struct iovec r[2] = {{x, 4}, {y, 7}};
    printf("preadv at 4: %zd \"%s\" \"%s\"\n", preadv(fd, r, 2, 4), x, y);
    write(fd, "ab", 2);
    lseek(fd, 0, SEEK_SET);
    memset(x, 0, sizeof x);
    memset(y, 0, sizeof y);
    printf("preadv2 at -1 (the position): %zd \"%.4s\"\n", preadv2(fd, r, 1, -1, 0), x);
    printf("position after preadv2: %ld\n", (long)lseek(fd, 0, SEEK_CUR));
    printf("pwritev2 with RWF_APPEND: %zd\n", pwritev2(fd, w + 1, 1, 0, RWF_APPEND));
    printf("preadv2 with unknown flags: %s\n", err(preadv2(fd, r, 1, 0, 0x100000)));
    printf("preadv at a negative offset: %s\n", err(preadv(fd, r, 1, -2)));
    close(fd);
    show("vec");
    unlink("src");
    unlink("dst");
    unlink("copy");
    unlink("spliced");
    unlink("vec");
}

// ---- inotify ----------------------------------------------------------------

static const char *names[] = {
    "ACCESS", "MODIFY", "ATTRIB", "CLOSE_WRITE", "CLOSE_NOWRITE", "OPEN", "MOVED_FROM",
    "MOVED_TO", "CREATE", "DELETE", "DELETE_SELF", "MOVE_SELF",
};

static int dir_wd, file_wd;
static uint32_t last_cookie;

static void events(int in) {
    char buf[4096] __attribute__((aligned(8)));
    ssize_t n = read(in, buf, sizeof buf);
    if (n < 0) {
        printf("  read: %s\n", strerror(errno));
        return;
    }
    for (char *p = buf; p < buf + n;) {
        struct inotify_event *e = (struct inotify_event *)p;
        printf("  %s:", e->wd == dir_wd ? "dir" : e->wd == file_wd ? "file" : "?");
        for (int i = 0; i < 12; i++) {
            if (e->mask & (1u << i)) printf(" %s", names[i]);
        }
        if (e->mask & IN_IGNORED) printf(" IGNORED");
        if (e->mask & IN_ISDIR) printf(" ISDIR");
        if (e->len) printf(" \"%s\"", e->name);
        if (e->cookie) {
            printf(" cookie%s", last_cookie == 0 || last_cookie == e->cookie ? "" : " (new)");
            last_cookie = e->cookie;
        }
        printf("\n");
        p += sizeof *e + e->len;
    }
}

static void inotify(void) {
    int in = inotify_init1(IN_NONBLOCK | IN_CLOEXEC);
    printf("inotify_init1: %s\n", err(in));
    mkdir("w", 0755);
    dir_wd = inotify_add_watch(in, "w", IN_ALL_EVENTS);
    printf("watch dir: %s\n", err(dir_wd));
    printf("empty read: ");
    events(in);
    struct pollfd pfd = {in, POLLIN, 0};
    printf("poll when empty: %d\n", poll(&pfd, 1, 0));

    int fd = open("w/a", O_CREAT | O_WRONLY, 0644);
    printf("poll after a create: %d, revents %#x\n", poll(&pfd, 1, 0), pfd.revents);
    int queued = 0;
    ioctl(in, FIONREAD, &queued);
    printf("FIONREAD: %d\n", queued);
    write(fd, "x", 1);
    write(fd, "y", 1);
    close(fd);
    printf("create, write twice, close:\n");
    events(in);

    file_wd = inotify_add_watch(in, "w/a", IN_ATTRIB | IN_MODIFY | IN_DELETE_SELF | IN_MOVE_SELF |
                                               IN_OPEN | IN_CLOSE | IN_ACCESS);
    printf("watch file: %s, a second watch on it: same wd %s\n", err(file_wd),
           inotify_add_watch(in, "w/a", IN_ATTRIB | IN_MASK_ADD) == file_wd ? "yes" : "no");
    chmod("w/a", 0600);
    fd = open("w/a", O_RDONLY);
    char c;
    read(fd, &c, 1);
    close(fd);
    printf("chmod, open, read, close:\n");
    events(in);

    rename("w/a", "w/b");
    mkdir("w/sub", 0755);
    rename("w/b", "w/sub/c");
    printf("rename, mkdir, move into it:\n");
    events(in);
    unlink("w/sub/c");
    rmdir("w/sub");
    printf("unlink, rmdir:\n");
    events(in);

    // A short read: the next event does not fit.
    close(open("w/long-name-for-a-file", O_CREAT | O_WRONLY, 0644));
    char small[sizeof(struct inotify_event) + 4];
    printf("read into %zu bytes: %s\n", sizeof small, err(read(in, small, sizeof small)));
    events(in);
    printf("rm_watch: %s\n", err(inotify_rm_watch(in, dir_wd)));
    events(in);
    printf("rm_watch again: %s\n", err(inotify_rm_watch(in, dir_wd)));
    printf("watch a missing path: %s\n", err(inotify_add_watch(in, "missing", IN_ALL_EVENTS)));
    printf("IN_ONLYDIR on a file: %s\n",
           err(inotify_add_watch(in, "w/long-name-for-a-file", IN_ONLYDIR | IN_OPEN)));
    printf("empty mask: %s\n", err(inotify_add_watch(in, "w", 0)));
    int one = inotify_add_watch(in, "w", IN_CREATE | IN_ONESHOT);
    close(open("w/x", O_CREAT | O_WRONLY, 0644));
    close(open("w/y", O_CREAT | O_WRONLY, 0644));
    dir_wd = one;
    printf("one-shot watch, two creates:\n");
    events(in);
    unlink("w/x");
    unlink("w/y");
    unlink("w/long-name-for-a-file");
    rmdir("w");
    close(in);
}

// ---- Record locks -------------------------------------------------------------

static void lock_of(int fd, short type, off_t start, off_t len, const char *what, int cmd) {
    struct flock fl = {.l_type = type, .l_whence = SEEK_SET, .l_start = start, .l_len = len};
    printf("%s: %s\n", what, err(fcntl(fd, cmd, &fl)));
}

static void locks(void) {
    put("locked", "0123456789012345678901234567890");
    int fd = open("locked", O_RDWR);
    lock_of(fd, F_WRLCK, 0, 10, "parent write-locks 0-9", F_SETLK);
    lock_of(fd, F_RDLCK, 20, 5, "parent read-locks 20-24", F_SETLK);
    lock_of(fd, F_WRLCK, 5, 10, "parent's own locks never conflict", F_SETLK);
    int sync[2];
    pipe(sync);
    pid_t pid = fork();
    if (pid == 0) {
        int fd2 = open("locked", O_RDWR);
        struct flock fl = {.l_type = F_WRLCK, .l_whence = SEEK_SET, .l_start = 3, .l_len = 1};
        fcntl(fd2, F_GETLK, &fl);
        printf("child F_GETLK at 3: type %s, %ld+%ld, by parent: %s\n",
               fl.l_type == F_WRLCK ? "write" : fl.l_type == F_RDLCK ? "read" : "unlocked",
               (long)fl.l_start, (long)fl.l_len, fl.l_pid == getppid() ? "yes" : "no");
        fl = (struct flock){.l_type = F_RDLCK, .l_whence = SEEK_SET, .l_start = 22, .l_len = 1};
        fcntl(fd2, F_GETLK, &fl);
        printf("child F_GETLK read at 22: %s\n", fl.l_type == F_UNLCK ? "free" : "taken");
        lock_of(fd2, F_RDLCK, 20, 2, "child read-locks 20-21", F_SETLK);
        lock_of(fd2, F_WRLCK, 16, 3, "child write-locks 16-18", F_SETLK);
        lock_of(fd2, F_WRLCK, 14, 4, "child write-locks 14-17", F_SETLK);
        lock_of(fd2, F_WRLCK, 22, 1, "child write-locks 22", F_SETLK);
        write(sync[1], "w", 1);
        // Waits until the parent closes a descriptor of the file.
        lock_of(fd2, F_WRLCK, 0, 0, "child waits for the whole file", F_SETLKW);
        _exit(0);
    }
    char c;
    read(sync[0], &c, 1);
    usleep(50000);
    int other = open("locked", O_RDONLY);
    printf("parent closes another descriptor of the file\n");
    close(other);
    int status;
    waitpid(pid, &status, 0);
    printf("child done: %d\n", WEXITSTATUS(status));

    // Open file description locks belong to the description, not the
    // process: two descriptions of one process conflict.
    int a = open("locked", O_RDWR), b = open("locked", O_RDWR);
    lock_of(a, F_WRLCK, 0, 4, "OFD lock on a", F_OFD_SETLK);
    lock_of(b, F_WRLCK, 2, 4, "OFD lock on b, overlapping", F_OFD_SETLK);
    struct flock fl = {.l_type = F_WRLCK, .l_whence = SEEK_SET, .l_start = 0, .l_len = 1};
    fcntl(b, F_OFD_GETLK, &fl);
    printf("OFD F_GETLK from b: %s, pid %d\n", fl.l_type == F_WRLCK ? "write" : "other",
           fl.l_pid);
    lock_of(a, F_WRLCK, 0, 4, "OFD lock needs l_pid 0", F_OFD_SETLK);
    lock_of(fd, F_RDLCK, 0, 1, "process read lock over the OFD lock", F_SETLK);
    int ro = open("locked", O_RDONLY);
    lock_of(ro, F_WRLCK, 0, 1, "write lock on a read-only descriptor", F_SETLK);
    lock_of(fd, 7, 0, 1, "bad type", F_SETLK);
    close(ro);
    close(a);
    close(b);
    close(fd);
    unlink("locked");
}

static void filesystems(void) {
    struct statfs s;
    printf("statfs .: %s, tmpfs %s\n", err(statfs(".", &s)), s.f_type == 0x01021994 ? "yes" : "no");
    printf("statfs /proc: %s, proc %s\n", err(statfs("/proc", &s)), s.f_type == 0x9fa0 ? "yes" : "no");
    printf("statfs missing: %s\n", err(statfs("missing", &s)));
    printf("fstatfs bad fd: %s\n", err(fstatfs(99, &s)));
    statfs(".", &s);
    printf("name length: %ld, block size set: %s\n", (long)s.f_namelen, s.f_bsize > 0 ? "yes" : "no");
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    copies();
    inotify();
    locks();
    filesystems();
    return 0;
}
