
## lg2 against async

### w1 per_second

| clients | async (min–max) | lg2 (min–max) | lg2 ÷ async | A/A async (largest) | A/A lg2 (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 219,385 (218,334–220,243) | 233,600 (232,562–235,171) | 1.065 | 1.009 | 1.011 | difference |

### w1 p99_us

| clients | async (min–max) | lg2 (min–max) | lg2 ÷ async | A/A async (largest) | A/A lg2 (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 28.67 ms (28.16 ms–29.18 ms) | 60.42 ms (60.42 ms–62.46 ms) | 2.107 | 1.036 | 1.034 | difference |

### w1 p999_us

| clients | async (min–max) | lg2 (min–max) | lg2 ÷ async | A/A async (largest) | A/A lg2 (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 46.08 ms (46.08 ms–48.13 ms) | 71.68 ms (71.68 ms–75.78 ms) | 1.556 | 1.044 | 1.057 | difference |

### w1 server_cpu_run_us per request

| clients | async | lg2 | lg2 ÷ async |
|---|---|---|---|
| 2000 | 19.0 µs | 17.6 µs | 0.925 |

### w1 server_csw_run per request

| clients | async | lg2 | lg2 ÷ async |
|---|---|---|---|
| 2000 | 0.124 | 0.276 | 2.235 |

## lg_bg against async

### w1 per_second

| clients | async (min–max) | lg_bg (min–max) | lg_bg ÷ async | A/A async (largest) | A/A lg_bg (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 219,385 (218,334–220,243) | 186,367 (175,647–191,674) | 0.849 | 1.009 | 1.091 | difference |

### w1 p99_us

| clients | async (min–max) | lg_bg (min–max) | lg_bg ÷ async | A/A async (largest) | A/A lg_bg (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 28.67 ms (28.16 ms–29.18 ms) | 24.06 ms (23.04 ms–39.94 ms) | 0.839 | 1.036 | 1.733 | within A/A |

### w1 p999_us

| clients | async (min–max) | lg_bg (min–max) | lg_bg ÷ async | A/A async (largest) | A/A lg_bg (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 46.08 ms (46.08 ms–48.13 ms) | 40.96 ms (39.94 ms–143.36 ms) | 0.889 | 1.044 | 3.590 | within A/A |

### w1 server_cpu_run_us per request

| clients | async | lg_bg | lg_bg ÷ async |
|---|---|---|---|
| 2000 | 19.0 µs | 17.1 µs | 0.896 |

### w1 server_csw_run per request

| clients | async | lg_bg | lg_bg ÷ async |
|---|---|---|---|
| 2000 | 0.124 | 0.722 | 5.836 |

### w1 latency shape (merged histograms)

| clients | side | per second | p50 | p90 | p99 | p99.9 | p99 ÷ p50 |
|---|---|---|---|---|---|---|---|
| 2000 | async | 219,385 | 6.53 ms | 17.92 ms | 29.18 ms | 46.08 ms | 4.47 |
| 2000 | lg2 | 233,600 | 1.89 ms | 37.89 ms | 60.42 ms | 71.68 ms | 32.00 |
| 2000 | lg_bg | 186,367 | 9.98 ms | 17.92 ms | 25.09 ms | 67.58 ms | 2.51 |

### w1 per client, per request (medians of rounds)

| clients | side | client min ÷ p50 | client p1 ÷ p50 | client max ÷ p50 | server csw | server nivcsw | server CPU µs | server runnable µs | server P-core | load csw | load nivcsw | load CPU µs | load runnable µs | load P-core |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 2000 | async | 0.964 | 0.961 | 1.053 | 0.124 | 0.124 | 19.0 | 0.2 | 13% | 0.117 | 0.117 | 10.3 | 0.1 | 9% |
| 2000 | lg2 | 0.883 | 0.927 | 1.113 | 0.276 | 0.276 | 17.6 | 0.2 | 16% | 0.048 | 0.048 | 6.3 | 0.1 | 12% |
| 2000 | lg_bg | 0.984 | 1.000 | 1.050 | 0.722 | 0.722 | 17.1 | 0.3 | 26% | 0.180 | 0.180 | 12.4 | 0.1 | 0% |

### rounds with refused clients or failures

| load | clients | server | rounds | connect_failures (median) | failed |
|---|---|---|---|---|---|
