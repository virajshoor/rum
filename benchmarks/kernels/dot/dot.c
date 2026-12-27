#include <stdio.h>
#include <stdlib.h>

#define N 2000000
#define REPS 50

int main(void) {
    double *a = (double *)malloc((size_t)N * sizeof(double));
    double *b = (double *)malloc((size_t)N * sizeof(double));
    if (!a || !b) {
        fprintf(stderr, "allocation failed\n");
        free(a);
        free(b);
        return 1;
    }

    for (size_t i = 0; i < N; i++) {
        a[i] = (double)(i % 997) * 0.001 + 0.5;
        b[i] = (double)(i % 991) * 0.001 - 0.25;
    }

    double total = 0.0;
    for (size_t r = 0; r < REPS; r++) {
        double s = 0.0;
        for (size_t i = 0; i < N; i++) {
            s += a[i] * b[i];
        }
        total += s * 1e-9;
        a[r % N] += 1e-6;
    }

    printf("checksum: %.12e\n", total);
    free(a);
    free(b);
    return 0;
}
