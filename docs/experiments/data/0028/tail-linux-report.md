
### w1 per_second

| clients | threads (min–max) | async (min–max) | async ÷ threads | A/A threads (largest) | A/A async (largest) | verdict |
|---|---|---|---|---|---|---|
| 16 | 165,954 (161,879–168,777) | 135,270 (134,151–136,991) | 0.815 | 1.036 | 1.021 | difference |
| 512 | 168,011 (159,541–175,151) | 203,490 (202,201–209,832) | 1.211 | 1.098 | 1.038 | difference |
| 2000 | 132,434 (130,476–133,980) | 199,575 (197,290–205,798) | 1.507 | 1.027 | 1.043 | difference |

### w1 p99_us

| clients | threads (min–max) | async (min–max) | async ÷ threads | A/A threads (largest) | A/A async (largest) | verdict |
|---|---|---|---|---|---|---|
| 16 | 0.34 ms (0.31 ms–0.34 ms) | 0.23 ms (0.23 ms–0.24 ms) | 0.674 | 1.103 | 1.035 | difference |
| 512 | 9.98 ms (8.45 ms–11.52 ms) | 6.53 ms (6.27 ms–6.53 ms) | 0.654 | 1.286 | 1.041 | difference |
| 2000 | 60.42 ms (60.42 ms–60.42 ms) | 29.18 ms (28.16 ms–30.21 ms) | 0.483 | 1.000 | 1.036 | difference |

### w1 p999_us

| clients | threads (min–max) | async (min–max) | async ÷ threads | A/A threads (largest) | A/A async (largest) | verdict |
|---|---|---|---|---|---|---|
| 16 | 1.22 ms (1.18 ms–1.25 ms) | 0.50 ms (0.47 ms–0.50 ms) | 0.408 | 1.054 | 1.068 | difference |
| 512 | 16.90 ms (12.54 ms–19.97 ms) | 8.96 ms (8.45 ms–8.96 ms) | 0.530 | 1.347 | 1.061 | difference |
| 2000 | 67.58 ms (67.58 ms–67.58 ms) | 35.84 ms (35.84 ms–37.89 ms) | 0.530 | 1.000 | 1.057 | difference |

### w1 server_cpu_run_us per request

| clients | threads | async | async ÷ threads |
|---|---|---|---|
| 16 | 12.4 µs | 11.5 µs | 0.928 |
| 512 | 13.3 µs | 11.0 µs | 0.833 |
| 2000 | 17.2 µs | 11.5 µs | 0.673 |

### w1 server_csw_run per request

| clients | threads | async | async ÷ threads |
|---|---|---|---|
| 16 | 1.037 | 0.150 | 0.144 |
| 512 | 1.044 | 0.007 | 0.006 |
| 2000 | 1.067 | 0.005 | 0.004 |

### w1 latency shape (merged histograms)

| clients | side | per second | p50 | p90 | p99 | p99.9 | p99 ÷ p50 |
|---|---|---|---|---|---|---|---|
| 16 | threads | 165,954 | 0.09 ms | 0.14 ms | 0.33 ms | 1.25 ms | 3.81 |
| 16 | async | 135,270 | 0.12 ms | 0.18 ms | 0.24 ms | 0.49 ms | 2.00 |
| 512 | threads | 168,011 | 2.75 ms | 5.25 ms | 9.98 ms | 16.90 ms | 3.63 |
| 512 | async | 203,490 | 2.24 ms | 4.22 ms | 6.53 ms | 8.96 ms | 2.91 |
| 2000 | threads | 132,434 | 5.50 ms | 50.18 ms | 60.42 ms | 67.58 ms | 10.98 |
| 2000 | async | 199,575 | 8.06 ms | 19.97 ms | 29.18 ms | 35.84 ms | 3.62 |

### w1 per client, per request (medians of rounds)

| clients | side | client min ÷ p50 | client p1 ÷ p50 | client max ÷ p50 | server csw | server nivcsw | server CPU µs | server runnable µs | server P-core | load csw | load nivcsw | load CPU µs | load runnable µs | load P-core |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 16 | threads | 0.976 | 0.974 | 1.012 | 1.037 | 0.051 | 12.4 | 0.0 | – | 0.164 | 0.131 | 8.2 | 9.7 | – |
| 16 | async | 0.999 | 1.000 | 1.003 | 0.150 | 0.017 | 11.5 | 6.7 | – | 0.172 | 0.013 | 7.2 | 4.6 | – |
| 512 | threads | 0.971 | 0.976 | 1.016 | 1.044 | 0.044 | 13.3 | 0.0 | – | 0.342 | 0.342 | 8.9 | 11.4 | – |
| 512 | async | 0.972 | 0.958 | 0.999 | 0.007 | 0.004 | 11.0 | 6.7 | – | 0.007 | 0.002 | 6.7 | 6.5 | – |
| 2000 | threads | 0.900 | 0.937 | 1.098 | 1.067 | 0.053 | 17.2 | 28.7 | – | 0.300 | 0.300 | 10.9 | 15.0 | – |
| 2000 | async | 0.946 | 0.957 | 1.029 | 0.005 | 0.004 | 11.5 | 8.1 | – | 0.004 | 0.002 | 7.1 | 8.4 | – |

### rounds with refused clients or failures

| load | clients | server | rounds | connect_failures (median) | failed |
|---|---|---|---|---|---|
