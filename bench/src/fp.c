// Floating-point workload: a Mandelbrot set and an n-body style loop in
// double precision. Usage: fp [scale]
#include <math.h>
#include <stdio.h>
#include <stdlib.h>

static unsigned mandelbrot(unsigned size) {
    unsigned inside = 0;
    for (unsigned y = 0; y < size; y++)
        for (unsigned x = 0; x < size; x++) {
            double cr = 2.5 * x / size - 2.0, ci = 2.0 * y / size - 1.0;
            double zr = 0, zi = 0;
            unsigned i = 0;
            while (i < 100 && zr * zr + zi * zi < 4.0) {
                double t = zr * zr - zi * zi + cr;
                zi = 2 * zr * zi + ci;
                zr = t;
                i++;
            }
            inside += i == 100;
        }
    return inside;
}

static double bodies(unsigned steps) {
    double x[5] = {0, 1, 2, 3, 4}, y[5] = {0, 1, 0, -1, 2}, vx[5] = {0}, vy[5] = {0};
    for (unsigned s = 0; s < steps; s++) {
        for (int i = 0; i < 5; i++)
            for (int j = 0; j < 5; j++) {
                if (i == j) continue;
                double dx = x[j] - x[i], dy = y[j] - y[i];
                double d = sqrt(dx * dx + dy * dy) + 0.01;
                double f = 0.001 / (d * d * d);
                vx[i] += dx * f;
                vy[i] += dy * f;
            }
        for (int i = 0; i < 5; i++) {
            x[i] += vx[i];
            y[i] += vy[i];
        }
    }
    return x[0] + y[0];
}

int main(int argc, char **argv) {
    unsigned scale = argc > 1 ? (unsigned)atoi(argv[1]) : 1;
    unsigned inside = mandelbrot(300 * scale);
    double b = bodies(100000 * scale);
    printf("inside %u bodies %.6f\n", inside, b);
    return 0;
}
