// System call workload: cheap calls, small writes, file metadata and
// file creation. Usage: syscall [scale]
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <unistd.h>

int main(int argc, char **argv) {
    unsigned scale = argc > 1 ? (unsigned)atoi(argv[1]) : 1;
    unsigned long sum = 0;
    for (unsigned i = 0; i < 100000 * scale; i++) sum += getppid();
    int null = open("/dev/null", O_WRONLY);
    for (unsigned i = 0; i < 100000 * scale; i++) sum += write(null, "x", 1);
    close(null);
    struct stat st;
    for (unsigned i = 0; i < 50000 * scale; i++) sum += stat(".", &st) == 0;
    for (unsigned i = 0; i < 5000 * scale; i++) {
        int fd = open("bench.tmp", O_CREAT | O_WRONLY | O_TRUNC, 0644);
        sum += write(fd, "hello", 5);
        close(fd);
        unlink("bench.tmp");
    }
    printf("sum %lu\n", sum);
    return 0;
}
