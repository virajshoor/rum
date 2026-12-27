#include <math.h>
#include <stdio.h>
#include <stdlib.h>

#define N 512
#define STEPS 120
#define DT 0.01
#define EPS2 1e-4

int main(void) {
    double *x = (double *)malloc((size_t)N * sizeof(double));
    double *y = (double *)malloc((size_t)N * sizeof(double));
    double *z = (double *)malloc((size_t)N * sizeof(double));
    double *vx = (double *)malloc((size_t)N * sizeof(double));
    double *vy = (double *)malloc((size_t)N * sizeof(double));
    double *vz = (double *)malloc((size_t)N * sizeof(double));
    double *m = (double *)malloc((size_t)N * sizeof(double));
    if (!x || !y || !z || !vx || !vy || !vz || !m) {
        fprintf(stderr, "allocation failed\n");
        free(x); free(y); free(z);
        free(vx); free(vy); free(vz);
        free(m);
        return 1;
    }

    for (size_t i = 0; i < N; i++) {
        double f = (double)i;
        x[i] = (double)((i * 73 + 19) % 1000) * 0.002 - 1.0;
        y[i] = (double)((i * 41 + 37) % 1000) * 0.002 - 1.0;
        z[i] = (double)((i * 59 + 11) % 1000) * 0.002 - 1.0;
        vx[i] = (f * 0.001) - 0.25;
        vy[i] = (double)(i % 29) * 0.01 - 0.14;
        vz[i] = (double)(i % 31) * 0.01 - 0.15;
        m[i] = 1.0 + (double)(i % 17) * 0.05;
    }

    for (size_t step = 0; step < STEPS; step++) {
        for (size_t i = 0; i < N; i++) {
            double fx = 0.0;
            double fy = 0.0;
            double fz = 0.0;
            double xi = x[i];
            double yi = y[i];
            double zi = z[i];

            for (size_t j = 0; j < N; j++) {
                double dx = x[j] - xi;
                double dy = y[j] - yi;
                double dz = z[j] - zi;
                double dist2 = dx * dx + dy * dy + dz * dz + EPS2;
                double inv_dist = 1.0 / sqrt(dist2);
                double inv_dist3 = inv_dist * inv_dist * inv_dist;
                double s = m[j] * inv_dist3;
                fx += dx * s;
                fy += dy * s;
                fz += dz * s;
            }

            vx[i] += DT * fx;
            vy[i] += DT * fy;
            vz[i] += DT * fz;
        }

        for (size_t i = 0; i < N; i++) {
            x[i] += DT * vx[i];
            y[i] += DT * vy[i];
            z[i] += DT * vz[i];
        }
    }

    double checksum = 0.0;
    for (size_t i = 0; i < N; i++) {
        double ke = 0.5 * m[i] * (vx[i] * vx[i] + vy[i] * vy[i] + vz[i] * vz[i]);
        checksum += ke + x[i] + y[i] + z[i];
    }

    printf("checksum: %.12e\n", checksum);
    free(x); free(y); free(z);
    free(vx); free(vy); free(vz);
    free(m);
    return 0;
}
