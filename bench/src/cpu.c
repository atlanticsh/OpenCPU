// Integer workload: a prime sieve, an integer hash over an array and an
// insertion-free merge of sorted runs. Prints a checksum so the work cannot
// be optimized away. Usage: cpu [scale]
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static unsigned sieve(unsigned n) {
    unsigned char *composite = calloc(n + 1, 1);
    unsigned count = 0;
    for (unsigned i = 2; i <= n; i++) {
        if (composite[i]) continue;
        count++;
        for (unsigned long j = (unsigned long)i * i; j <= n; j += i) composite[j] = 1;
    }
    free(composite);
    return count;
}

static unsigned long hash(unsigned n) {
    unsigned long h = 1469598103934665603UL;
    for (unsigned i = 0; i < n; i++) {
        h ^= i * 2654435761u;
        h *= 1099511628211UL;
        h = (h << 13) | (h >> 51);
    }
    return h;
}

static int cmp(const void *a, const void *b) {
    unsigned x = *(const unsigned *)a, y = *(const unsigned *)b;
    return (x > y) - (x < y);
}

static unsigned long sort_sum(unsigned n) {
    unsigned *v = malloc(n * sizeof *v);
    unsigned s = 12345;
    for (unsigned i = 0; i < n; i++) {
        s = s * 1103515245u + 12345u;
        v[i] = s >> 8;
    }
    qsort(v, n, sizeof *v, cmp);
    unsigned long sum = 0;
    for (unsigned i = 0; i < n; i += 97) sum += v[i];
    free(v);
    return sum;
}

int main(int argc, char **argv) {
    unsigned scale = argc > 1 ? (unsigned)atoi(argv[1]) : 1;
    unsigned primes = sieve(2000000 * scale);
    unsigned long h = hash(20000000 * scale);
    unsigned long s = sort_sum(300000 * scale);
    printf("primes %u hash %lx sorted %lu\n", primes, h, s);
    return 0;
}
