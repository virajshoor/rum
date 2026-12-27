#include <stdio.h>
#include <stdlib.h>

#define N 512
#define STEPS 600

int main(void) {
    size_t nn = (size_t)N * (size_t)N;
    double *a = (double *)malloc(nn * sizeof(double));
    double *b = (double *)malloc(nn * sizeof(double));
    if (!a || !b) {
        fprintf(stderr, "allocation failed\n");
        free(a);
        free(b);
        return 1;
    }

    for (size_t i = 0; i < N; i++) {
        for (size_t j = 0; j < N; j++) {
            double val;
            if (i == 0 || j == 0) {
                val = 1.0;
            } else if (i == N - 1 || j == N - 1) {
                val = 0.0;
            } else {
                val = 0.5 * (double)((i + j) % 7) * 0.1;
            }
            a[i * N + j] = val;
            b[i * N + j] = val;
        }
    }

    for (size_t step = 0; step < STEPS; step++) {
        for (size_t i = 1; i < N - 1; i++) {
            size_t row = i * N;
            size_t row_up = (i - 1) * N;
            size_t row_dn = (i + 1) * N;
            for (size_t j = 1; j < N - 1; j++) {
                b[row + j] = 0.2
                    * (a[row + j]
                        + a[row_up + j]
                        + a[row_dn + j]
                        + a[row + j - 1]
                        + a[row + j + 1]);
            }
        }
        double *tmp = a;
        a = b;
        b = tmp;
    }

    double checksum = 0.0;
    for (size_t i = 0; i < nn; i++) {
        checksum += a[i];
    }

    printf("checksum: %.12e\n", checksum);
    free(a);
    free(b);
    return 0;
}
