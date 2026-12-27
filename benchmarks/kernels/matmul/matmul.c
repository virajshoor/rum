#include <stdio.h>
#include <stdlib.h>

#define N 576

int main(void) {
    size_t nn = (size_t)N * (size_t)N;
    double *a = (double *)malloc(nn * sizeof(double));
    double *b = (double *)malloc(nn * sizeof(double));
    double *c = (double *)calloc(nn, sizeof(double));
    if (!a || !b || !c) {
        fprintf(stderr, "allocation failed\n");
        free(a);
        free(b);
        free(c);
        return 1;
    }

    for (size_t i = 0; i < N; i++) {
        for (size_t j = 0; j < N; j++) {
            a[i * N + j] = (double)((i * 31 + j * 17) % 100) * 0.01;
            b[i * N + j] = (double)((i * 13 + j * 29) % 100) * 0.01;
        }
    }

    for (size_t i = 0; i < N; i++) {
        size_t row_i = i * N;
        for (size_t k = 0; k < N; k++) {
            double aik = a[row_i + k];
            size_t row_k = k * N;
            for (size_t j = 0; j < N; j++) {
                c[row_i + j] += aik * b[row_k + j];
            }
        }
    }

    double checksum = 0.0;
    for (size_t i = 0; i < nn; i++) {
        checksum += c[i];
    }

    printf("checksum: %.12e\n", checksum);
    free(a);
    free(b);
    free(c);
    return 0;
}
