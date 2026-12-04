// File system behavior, checked against a real Linux kernel (through
// qemu-riscv64): run in an empty working directory, it creates, reads,
// links, renames and removes files and directories, printing results that
// do not depend on the machine (no inode numbers, no current times).
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(expr) report(#expr, (long)(expr))

static void report(const char *what, long r) {
    if (r < 0)
        printf("%s = -1 errno %d\n", what, errno);
    else
        printf("%s = %ld\n", what, r);
}

static void show_stat(const char *path, int follow) {
    struct stat st;
    int r = follow ? stat(path, &st) : lstat(path, &st);
    if (r < 0) {
        printf("stat %s: errno %d\n", path, errno);
        return;
    }
    const char *type = S_ISREG(st.st_mode)   ? "file"
                       : S_ISDIR(st.st_mode) ? "dir"
                       : S_ISLNK(st.st_mode) ? "symlink"
                       : S_ISCHR(st.st_mode) ? "chardev"
                                             : "other";
    printf("stat %s: %s mode %o size %lld nlink %ld\n", path, type,
           st.st_mode & 07777, (long long)st.st_size, (long)st.st_nlink);
}

static void cat(const char *path) {
    char buf[256];
    int fd = open(path, O_RDONLY);
    if (fd < 0) {
        printf("cat %s: errno %d\n", path, errno);
        return;
    }
    ssize_t n = read(fd, buf, sizeof buf - 1);
    buf[n < 0 ? 0 : n] = 0;
    printf("cat %s: [%s]\n", path, buf);
    close(fd);
}

static int cmp(const void *a, const void *b) {
    return strcmp(*(char *const *)a, *(char *const *)b);
}

static void ls(const char *path) {
    DIR *d = opendir(path);
    if (!d) {
        printf("ls %s: errno %d\n", path, errno);
        return;
    }
    char *names[64];
    int n = 0;
    struct dirent *e;
    while ((e = readdir(d)) && n < 64)
        names[n++] = strdup(e->d_name);
    closedir(d);
    qsort(names, n, sizeof names[0], cmp);
    printf("ls %s:", path);
    for (int i = 0; i < n; i++) {
        printf(" %s", names[i]);
        free(names[i]);
    }
    printf("\n");
}

int main(void) {
    char buf[64];
    umask(022);

    CHECK(mkdir("d", 0777));
    show_stat("d", 1);
    CHECK(mkdir("d", 0777));

    int fd = open("d/a.txt", O_CREAT | O_WRONLY | O_TRUNC, 0644);
    CHECK(fd);
    CHECK(write(fd, "hello\n", 6));
    CHECK(close(fd));
    fd = open("d/a.txt", O_WRONLY | O_APPEND);
    CHECK(write(fd, "world\n", 6));
    CHECK(close(fd));
    cat("d/a.txt");
    show_stat("d/a.txt", 1);

    fd = open("d/a.txt", O_RDWR);
    CHECK(lseek(fd, 2, SEEK_SET));
    CHECK(read(fd, buf, 3));
    printf("read [%.3s]\n", buf);
    CHECK(lseek(fd, 0, SEEK_END));
    CHECK(lseek(fd, -3, SEEK_CUR));
    CHECK(pread(fd, buf, 5, 6));
    printf("pread [%.5s]\n", buf);
    CHECK(lseek(fd, 0, SEEK_CUR));
    int fd2 = dup(fd);
    CHECK(lseek(fd2, 1, SEEK_SET));
    CHECK(lseek(fd, 0, SEEK_CUR));
    CHECK(fcntl(fd, F_GETFL) & O_ACCMODE);
    CHECK(fcntl(fd2, F_GETFD));
    CHECK(fcntl(fd2, F_SETFD, FD_CLOEXEC));
    CHECK(fcntl(fd2, F_GETFD));
    CHECK(close(fd2));
    CHECK(pwrite(fd, "HE", 2, 0));
    CHECK(close(fd));
    cat("d/a.txt");

    CHECK(link("d/a.txt", "d/b.txt"));
    show_stat("d/a.txt", 1);
    CHECK(symlink("a.txt", "d/c"));
    show_stat("d/c", 0);
    show_stat("d/c", 1);
    ssize_t n = readlink("d/c", buf, sizeof buf);
    CHECK(n);
    printf("readlink [%.*s]\n", (int)n, buf);
    CHECK(readlink("d/a.txt", buf, sizeof buf));
    CHECK(rename("d/b.txt", "d/e.txt"));
    CHECK(access("d/e.txt", F_OK));
    CHECK(access("d/b.txt", F_OK));
    ls("d");

    CHECK(truncate("d/a.txt", 3));
    cat("d/c");
    show_stat("d/e.txt", 1);

    fd = open("d/a.txt", O_RDONLY);
    CHECK(unlink("d/a.txt"));
    CHECK(read(fd, buf, 3));
    printf("after unlink [%.3s]\n", buf);
    CHECK(close(fd));
    cat("d/c");
    show_stat("d/e.txt", 1);

    CHECK(open("d/e.txt", O_CREAT | O_EXCL | O_WRONLY, 0600));
    CHECK(open("d/nope", O_RDONLY));
    CHECK(open("d", O_WRONLY));
    CHECK(open("d/e.txt/x", O_RDONLY));
    CHECK(open("d/e.txt", O_RDONLY | O_DIRECTORY));
    CHECK(mkdir("d/sub/deeper", 0755));
    CHECK(rmdir("d"));
    CHECK(rmdir("d/e.txt"));
    CHECK(unlink("d"));

    CHECK(mkdir("d/sub", 0700));
    CHECK(chdir("d/sub"));
    CHECK(getcwd(buf, sizeof buf) != NULL);
    printf("cwd ends with [%s]\n", strrchr(buf, '/'));
    fd = open("../e.txt", O_RDONLY);
    CHECK(read(fd, buf, 3));
    CHECK(close(fd));
    CHECK(chdir("../.."));
    show_stat("d/sub", 1);
    CHECK(chmod("d/e.txt", 0600));
    show_stat("d/e.txt", 1);

    struct timespec times[2] = {{1000000, 0}, {2000000, 500}};
    CHECK(utimensat(AT_FDCWD, "d/e.txt", times, 0));
    struct stat st;
    stat("d/e.txt", &st);
    printf("times %lld %lld %ld\n", (long long)st.st_atime, (long long)st.st_mtime,
           st.st_mtim.tv_nsec);

    FILE *f = fopen("d/notes", "w");
    fprintf(f, "line %d\nline %d\n", 1, 2);
    fclose(f);
    f = fopen("d/notes", "r");
    while (fgets(buf, sizeof buf, f))
        printf("fgets [%s]", buf);
    fclose(f);

    fd = open("/dev/null", O_RDWR);
    CHECK(write(fd, "xyz", 3));
    CHECK(read(fd, buf, 3));
    CHECK(close(fd));
    fd = open("/dev/zero", O_RDONLY);
    memset(buf, 1, 4);
    CHECK(read(fd, buf, 4));
    printf("zero %d%d%d%d\n", buf[0], buf[1], buf[2], buf[3]);
    CHECK(close(fd));
    show_stat("/dev/null", 1);

    ls("d");
    ls("d/sub");
    CHECK(unlink("d/c"));
    CHECK(unlink("d/e.txt"));
    CHECK(unlink("d/notes"));
    CHECK(rmdir("d/sub"));
    CHECK(rmdir("d"));
    show_stat("d", 1);

    // fallocate: grows a file (mode 0), or leaves its size (KEEP_SIZE).
    fd = open("big", O_CREAT | O_RDWR, 0644);
    printf("fallocate: %d", fallocate(fd, 0, 0, 10000));
    fstat(fd, &st);
    printf(" size %lld", (long long)st.st_size);
    printf(", keep size %d", fallocate(fd, FALLOC_FL_KEEP_SIZE, 0, 50000));
    fstat(fd, &st);
    printf(" size %lld", (long long)st.st_size);
    printf(", bad length %d %s\n", fallocate(fd, 0, 0, 0), strerror(errno));
    close(fd);

    // flock: locks belong to the open file description.
    int a = open("big", O_RDONLY), b = open("big", O_RDONLY);
    int a2 = dup(a);
    printf("flock ex: %d", flock(a, LOCK_EX));
    printf(", other ex nb: %d %s", flock(b, LOCK_EX | LOCK_NB), strerror(errno));
    printf(", other sh nb: %d", flock(b, LOCK_SH | LOCK_NB));
    printf(", dup ex: %d\n", flock(a2, LOCK_EX | LOCK_NB));
    close(a);
    printf("after closing one of two: other nb %d", flock(b, LOCK_EX | LOCK_NB));
    close(a2);
    printf(", after the last: %d\n", flock(b, LOCK_EX | LOCK_NB));
    flock(b, LOCK_UN);
    // Shared locks coexist; a child waits for an exclusive one.
    int c = open("big", O_RDONLY);
    printf("two shared: %d %d\n", flock(b, LOCK_SH), flock(c, LOCK_SH | LOCK_NB));
    flock(c, LOCK_UN);
    fflush(stdout);
    pid_t pid = fork();
    if (pid == 0) {
        int d = open("big", O_RDONLY);
        int nb = flock(d, LOCK_EX | LOCK_NB);
        int blocking = flock(d, LOCK_EX);
        printf("child: nb %d, then waited and got it: %d\n", nb, blocking);
        fflush(stdout);
        _exit(0);
    }
    usleep(100000);
    flock(b, LOCK_UN);
    int status;
    waitpid(pid, &status, 0);
    close(b);
    close(c);
    CHECK(unlink("big"));
    return 0;
}
