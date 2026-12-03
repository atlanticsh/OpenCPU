// A small C program linked statically against musl: stdio, malloc (which
// uses mmap for large blocks), string functions, 64-bit multiplication and
// division. Exits with status 3.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int main(int argc, char **argv) {
    (void)argv;
    printf("Hello, world!\n");
    printf("argc=%d\n", argc);

    char *buf = malloc(200000);
    if (!buf) return 1;
    memset(buf, 'x', 199999);
    buf[199999] = 0;
    printf("strlen=%zu\n", strlen(buf));
    free(buf);

    long long f = 1;
    for (int i = 2; i <= 20; i++) f *= i;
    volatile int seven = 7, minus_seven = -7, two = 2, three = 3;
    printf("20!=%lld 7/2=%d 7%%3=%d -7/2=%d -7%%2=%d\n", f, seven / two,
           seven % three, minus_seven / two, minus_seven % two);
    fprintf(stderr, "to stderr\n");
    return 3;
}
