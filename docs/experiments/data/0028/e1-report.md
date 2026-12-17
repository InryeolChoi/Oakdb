
### w1 per_second

| clients | threads (min–max) | async (min–max) | async ÷ threads | A/A threads (largest) | A/A async (largest) | verdict |
|---|---|---|---|---|---|---|
| 512 | 223,055 (222,557–224,181) | 218,191 (217,652–219,536) | 0.978 | 1.007 | 1.009 | difference |
| 2000 | 198,001 (196,689–199,137) | 218,751 (217,740–219,509) | 1.105 | 1.012 | 1.007 | difference |

### w1 p99_us

| clients | threads (min–max) | async (min–max) | async ÷ threads | A/A threads (largest) | A/A async (largest) | verdict |
|---|---|---|---|---|---|---|
| 512 | 8.70 ms (8.45 ms–9.98 ms) | 7.04 ms (7.04 ms–7.04 ms) | 0.809 | 1.182 | 1.000 | difference |
| 2000 | 18.94 ms (15.10 ms–26.11 ms) | 28.67 ms (28.16 ms–29.18 ms) | 1.514 | 1.619 | 1.036 | within A/A |

### w1 p999_us

| clients | threads (min–max) | async (min–max) | async ÷ threads | A/A threads (largest) | A/A async (largest) | verdict |
|---|---|---|---|---|---|---|
| 512 | 16.26 ms (14.59 ms–17.92 ms) | 11.01 ms (11.01 ms–11.52 ms) | 0.677 | 1.228 | 1.047 | difference |
| 2000 | 33.79 ms (28.16 ms–50.18 ms) | 46.08 ms (44.03 ms–46.08 ms) | 1.364 | 1.719 | 1.047 | within A/A |

### w1 server_cpu_run_us per request

| clients | threads | async | async ÷ threads |
|---|---|---|---|
| 512 | 18.2 µs | 19.0 µs | 1.042 |
| 2000 | 18.7 µs | 19.0 µs | 1.016 |

### w1 server_csw_run per request

| clients | threads | async | async ÷ threads |
|---|---|---|---|
| 512 | 1.057 | 0.149 | 0.141 |
| 2000 | 1.046 | 0.122 | 0.116 |

### w1 latency shape (merged histograms)

| clients | side | per second | p50 | p90 | p99 | p99.9 | p99 ÷ p50 |
|---|---|---|---|---|---|---|---|
| 512 | threads | 223,055 | 1.95 ms | 3.90 ms | 8.96 ms | 16.90 ms | 4.59 |
| 512 | async | 218,191 | 2.11 ms | 4.22 ms | 7.04 ms | 11.01 ms | 3.33 |
| 2000 | threads | 198,001 | 9.98 ms | 11.01 ms | 20.99 ms | 39.94 ms | 2.10 |
| 2000 | async | 218,751 | 6.53 ms | 17.92 ms | 29.18 ms | 46.08 ms | 4.47 |

### w1 per client, per request (medians of rounds)

| clients | side | client min ÷ p50 | client p1 ÷ p50 | client max ÷ p50 | server csw | server nivcsw | server CPU µs | server runnable µs | server P-core | load csw | load nivcsw | load CPU µs | load runnable µs | load P-core |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 512 | threads | 0.980 | 1.000 | 1.028 | 1.057 | 0.057 | 18.2 | 0.5 | 14% | 0.025 | 0.025 | 9.7 | 0.0 | 5% |
| 512 | async | 0.997 | 1.000 | 1.034 | 0.149 | 0.149 | 19.0 | 0.1 | 12% | 0.135 | 0.135 | 10.4 | 0.0 | 8% |
| 2000 | threads | 0.969 | 0.957 | 1.005 | 1.046 | 0.046 | 18.7 | 1.2 | 18% | 0.084 | 0.084 | 10.3 | 0.1 | 7% |
| 2000 | async | 0.965 | 0.961 | 1.048 | 0.122 | 0.122 | 19.0 | 0.2 | 13% | 0.116 | 0.116 | 10.3 | 0.0 | 9% |

### rounds with refused clients or failures

| load | clients | server | rounds | connect_failures (median) | failed |
|---|---|---|---|---|---|
