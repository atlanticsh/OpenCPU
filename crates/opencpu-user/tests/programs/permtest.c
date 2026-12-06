// Users and permissions, as an ordinary user, in an empty directory: user
// and group ids (getresuid, setuid, setreuid, setresuid, setfsuid,
// setgroups), permission bits on open, access, exec, directories (search,
// write, listing), chmod and chown rules, the set-user-ID bit dropped by a
// write, utimensat's rules, the sticky /tmp, files owned by root
// (/etc/hosts), and /proc: self/stat, self/status, self/cmdline, another
// process's stat (sleeping, zombie), the process directories, mounts,
// uptime and loadavg.
//
// Prints nothing that depends on the machine (user names, other groups,
// times).
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <grp.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/fsuid.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static const char *err(int r) {
    return r >= 0 ? "ok" : strerror(errno);
}

static void ids(void) {
    uid_t r, e, s;
    gid_t gr, ge, gs;
    getresuid(&r, &e, &s);
    getresgid(&gr, &ge, &gs);
    printf("uids %d %d %d, gids %d %d %d\n", r, e, s, gr, ge, gs);
    uid_t me = getuid();
    printf("setuid(0): %s\n", err(setuid(0)));
    printf("setuid(self): %s\n", err(setuid(me)));
    printf("seteuid(0): %s\n", err(seteuid(0)));
    printf("setreuid(-1, self): %s\n", err(setreuid(-1, me)));
    printf("setresuid(-1, -1, -1): %s\n", err(setresuid(-1, -1, -1)));
    printf("setresuid(self, self, 0): %s\n", err(setresuid(me, me, 0)));
    printf("setgid(0): %s\n", err(setgid(0)));
    printf("setregid(-1, 0): %s\n", err(setregid(-1, 0)));
    printf("setgroups: %s\n", err(setgroups(0, NULL)));
    printf("setfsuid(0) returns %d\n", setfsuid(0));
    printf("and fsuid stays %d\n", setfsuid(-1));
    printf("setfsgid(0) returns %d\n", setfsgid(0));
    printf("getgroups count: %s\n", getgroups(0, NULL) >= 1 ? "at least 1" : "none");
}

static void mode_of(const char *path) {
    struct stat st;
    if (stat(path, &st) != 0) {
        printf("stat %s: %s\n", path, strerror(errno));
        return;
    }
    printf("%s: mode %04o, mine %s\n", path, st.st_mode & 07777,
           st.st_uid == getuid() && st.st_gid == getgid() ? "yes" : "no");
}

static void files(void) {
    umask(022);
    int fd = open("f", O_CREAT | O_WRONLY, 0666);
    write(fd, "data\n", 5);
    close(fd);
    mode_of("f");
    chmod("f", 0);
    printf("open 0000 for reading: %s\n", err(open("f", O_RDONLY)));
    printf("access R_OK: %s\n", err(access("f", R_OK)));
    printf("access F_OK: %s\n", err(access("f", F_OK)));
    chmod("f", 0400);
    printf("open 0400 for writing: %s\n", err(open("f", O_WRONLY)));
    printf("open 0400 with O_TRUNC: %s\n", err(open("f", O_RDONLY | O_TRUNC)));
    fd = open("f", O_RDONLY);
    printf("open 0400 for reading: %s\n", err(fd));
    close(fd);
    printf("truncate 0400: %s\n", err(truncate("f", 0)));
    printf("access W_OK: %s\n", err(access("f", W_OK)));
    printf("faccessat AT_EACCESS W_OK: %s\n", err(faccessat(AT_FDCWD, "f", W_OK, AT_EACCESS)));
    chmod("f", 0644);
    printf("execve a file without x: ");
    fflush(stdout);
    pid_t pid = fork();
    if (pid == 0) {
        char *argv[] = {"f", NULL};
        execve("./f", argv, NULL);
        printf("%s\n", strerror(errno));
        _exit(0);
    }
    waitpid(pid, NULL, 0);

    // A write by anyone but root drops the set-user-ID bit.
    chmod("f", 04755);
    mode_of("f");
    fd = open("f", O_WRONLY | O_APPEND);
    write(fd, "more\n", 5);
    close(fd);
    mode_of("f");

    printf("chown to root: %s\n", err(chown("f", 0, -1)));
    printf("chown to group root: %s\n", err(chown("f", -1, 0)));
    printf("chown to myself: %s\n", err(chown("f", getuid(), getgid())));
    printf("chmod /etc/hosts: %s\n", err(chmod("/etc/hosts", 0777)));
    printf("open /etc/hosts for writing: %s\n", err(open("/etc/hosts", O_WRONLY)));
    printf("chown /etc/hosts: %s\n", err(chown("/etc/hosts", getuid(), -1)));
    struct timespec ts[2] = {{1, 0}, {1, 0}};
    printf("utimensat /etc/hosts to a time: %s\n",
           err(utimensat(AT_FDCWD, "/etc/hosts", ts, 0)));
    printf("utimensat /etc/hosts to now: %s\n", err(utimensat(AT_FDCWD, "/etc/hosts", NULL, 0)));
    printf("utimensat f to a time: %s\n", err(utimensat(AT_FDCWD, "f", ts, 0)));
    struct stat st;
    stat("/tmp", &st);
    printf("/tmp is sticky and world-writable: %s\n",
           (st.st_mode & 01777) == 01777 ? "yes" : "no");
    stat("/etc/hosts", &st);
    printf("/etc/hosts belongs to root: %s\n", st.st_uid == 0 ? "yes" : "no");
}

static void dirs(void) {
    mkdir("d", 0755);
    close(open("d/x", O_CREAT | O_WRONLY, 0644));
    chmod("d", 0555);
    printf("create in 0555: %s\n", err(open("d/y", O_CREAT | O_WRONLY, 0644)));
    printf("unlink in 0555: %s\n", err(unlink("d/x")));
    printf("rename out of 0555: %s\n", err(rename("d/x", "x")));
    printf("mkdir in 0555: %s\n", err(mkdir("d/sub", 0755)));
    printf("rmdir 0555 itself: %s\n", err(rmdir("d") ));
    chmod("d", 0644);
    struct stat st;
    printf("stat through 0644: %s\n", err(stat("d/x", &st)));
    printf("chdir into 0644: %s\n", err(chdir("d")));
    DIR *dir = opendir("d");
    int names = 0;
    struct dirent *e;
    while (dir && (e = readdir(dir))) names += e->d_name[0] != '.';
    printf("list 0644: %s, %d name\n", dir ? "ok" : strerror(errno), names);
    if (dir) closedir(dir);
    chmod("d", 0311);
    printf("list 0311: %s\n", opendir("d") ? "ok" : strerror(errno));
    printf("stat through 0311: %s\n", err(stat("d/x", &st)));
    printf("access X_OK on 0311: %s\n", err(access("d", X_OK)));
    chmod("d", 0755);
    unlink("d/x");
    rmdir("d");

    // A setgid directory hands its group and its setgid bit down.
    mkdir("g", 0755);
    chmod("g", 02755);
    mkdir("g/sub", 0755);
    mode_of("g/sub");
    rmdir("g/sub");
    rmdir("g");
}

/// Field `n` (1-based) of /proc/PID/stat, after the command name.
static int stat_field(const char *path, int n, char *out, size_t size) {
    char buf[1024];
    int fd = open(path, O_RDONLY);
    if (fd < 0) return -1;
    ssize_t len = read(fd, buf, sizeof buf - 1);
    close(fd);
    if (len <= 0) return -1;
    buf[len] = 0;
    if (n == 2) {
        char *open_paren = strchr(buf, '('), *close_paren = strrchr(buf, ')');
        snprintf(out, size, "%.*s", (int)(close_paren - open_paren + 1), open_paren);
        return 0;
    }
    if (n == 1) {
        snprintf(out, size, "%.*s", (int)strcspn(buf, " "), buf);
        return 0;
    }
    char *p = strrchr(buf, ')') + 2;
    for (int i = 3; i < n; i++) p = strchr(p, ' ') + 1;
    snprintf(out, size, "%.*s", (int)strcspn(p, " \n"), p);
    return 0;
}

static void status_line(const char *path, const char *key) {
    FILE *f = fopen(path, "r");
    char line[256];
    while (f && fgets(line, sizeof line, f)) {
        if (strncmp(line, key, strlen(key)) == 0 && line[strlen(key)] == ':') {
            printf("status %s", line);
        }
    }
    if (f) fclose(f);
}

static void proc(int argc, char **argv) {
    char field[64], path[64];
    stat_field("/proc/self/stat", 1, field, sizeof field);
    printf("stat pid is getpid: %s\n", atoi(field) == getpid() ? "yes" : "no");
    stat_field("/proc/self/stat", 2, field, sizeof field);
    printf("stat comm: %s\n", field);
    stat_field("/proc/self/stat", 3, field, sizeof field);
    printf("stat state: %s\n", field);
    stat_field("/proc/self/stat", 4, field, sizeof field);
    printf("stat ppid is getppid: %s\n", atoi(field) == getppid() ? "yes" : "no");
    stat_field("/proc/self/stat", 5, field, sizeof field);
    printf("stat pgrp is getpgrp: %s\n", atoi(field) == getpgrp() ? "yes" : "no");

    // Status: only lines that come from this process, not qemu.
    char status[64];
    snprintf(status, sizeof status, "/proc/%d/status", getpid());
    status_line(status, "Uid");
    status_line(status, "Gid");
    FILE *f = fopen("/proc/self/status", "r");
    char line[256];
    int pid_ok = 0;
    while (f && fgets(line, sizeof line, f)) {
        if (strncmp(line, "Pid:", 4) == 0) pid_ok = atoi(line + 4) == getpid();
    }
    if (f) fclose(f);
    printf("status Pid is getpid: %s\n", pid_ok ? "yes" : "no");

    // The arguments after the program's path.
    char cmdline[256];
    int fd = open("/proc/self/cmdline", O_RDONLY);
    ssize_t n = read(fd, cmdline, sizeof cmdline);
    close(fd);
    int args = 0;
    printf("cmdline:");
    for (ssize_t i = 0; i < n; i += strlen(cmdline + i) + 1) {
        if (args++ > 0) printf(" [%s]", cmdline + i);
    }
    printf(" (%d words, argc %d)\n", args, argc);
    (void)argv;

    // A child asleep in a read, then a zombie.
    int p[2];
    pipe(p);
    pid_t pid = fork();
    if (pid == 0) {
        char c;
        read(p[0], &c, 1);
        _exit(0);
    }
    usleep(20000);
    snprintf(path, sizeof path, "/proc/%d/stat", pid);
    stat_field(path, 3, field, sizeof field);
    printf("child asleep in read: state %s", field);
    stat_field(path, 4, field, sizeof field);
    printf(", ppid is us: %s\n", atoi(field) == getpid() ? "yes" : "no");
    char dir[32];
    snprintf(dir, sizeof dir, "%d", pid);
    DIR *d = opendir("/proc");
    struct dirent *e;
    int found = 0, self = 0;
    while (d && (e = readdir(d))) {
        found |= strcmp(e->d_name, dir) == 0;
        self |= strcmp(e->d_name, "self") == 0;
    }
    if (d) closedir(d);
    printf("/proc lists the child: %s, and self: %s\n", found ? "yes" : "no", self ? "yes" : "no");
    write(p[1], "x", 1);
    siginfo_t si;
    waitid(P_PID, pid, &si, WEXITED | WNOWAIT);
    stat_field(path, 3, field, sizeof field);
    printf("child exited, not reaped: state %s\n", field);
    waitpid(pid, NULL, 0);
    printf("reaped: %s\n", err(open(path, O_RDONLY)));
    printf("/proc/1000000/stat: %s\n", err(open("/proc/1000000/stat", O_RDONLY)));

    f = fopen("/proc/mounts", "r");
    int root = 0;
    char dev[128], where[128];
    while (f && fscanf(f, "%127s %127s %*[^\n]", dev, where) == 2) root |= strcmp(where, "/") == 0;
    if (f) fclose(f);
    printf("/proc/mounts has /: %s\n", root ? "yes" : "no");
    double up, idle;
    f = fopen("/proc/uptime", "r");
    printf("/proc/uptime parses: %s\n",
           f && fscanf(f, "%lf %lf", &up, &idle) == 2 && up > 0 ? "yes" : "no");
    if (f) fclose(f);
    double l1, l5, l15;
    int running, total, last;
    f = fopen("/proc/loadavg", "r");
    printf("/proc/loadavg parses: %s\n",
           f && fscanf(f, "%lf %lf %lf %d/%d %d", &l1, &l5, &l15, &running, &total, &last) == 6 &&
                   running >= 1 && total >= running
               ? "yes"
               : "no");
    if (f) fclose(f);
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    ids();
    files();
    dirs();
    proc(argc, argv);
    unlink("f");
    return 0;
}
