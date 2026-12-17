
## noclose against async

### w1 per_second

| clients | async (min–max) | noclose (min–max) | noclose ÷ async | A/A async (largest) | A/A noclose (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 218,616 (218,270–219,886) | 222,304 (221,954–223,982) | 1.017 | 1.006 | 1.009 | difference |

### w1 p99_us

| clients | async (min–max) | noclose (min–max) | noclose ÷ async | A/A async (largest) | A/A noclose (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 29.18 ms (28.16 ms–29.18 ms) | 27.14 ms (27.14 ms–27.14 ms) | 0.930 | 1.036 | 1.000 | difference |

### w1 p999_us

| clients | async (min–max) | noclose (min–max) | noclose ÷ async | A/A async (largest) | A/A noclose (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 46.08 ms (46.08 ms–48.13 ms) | 44.03 ms (41.98 ms–44.03 ms) | 0.956 | 1.044 | 1.049 | within A/A |

### w1 server_cpu_run_us per request

| clients | async | noclose | noclose ÷ async |
|---|---|---|---|
| 2000 | 19.1 µs | 17.9 µs | 0.935 |

### w1 server_csw_run per request

| clients | async | noclose | noclose ÷ async |
|---|---|---|---|
| 2000 | 0.127 | 0.065 | 0.510 |

## nolifo against async

### w1 per_second

| clients | async (min–max) | nolifo (min–max) | nolifo ÷ async | A/A async (largest) | A/A nolifo (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 218,616 (218,270–219,886) | 218,449 (217,136–219,058) | 0.999 | 1.006 | 1.009 | within A/A |

### w1 p99_us

| clients | async (min–max) | nolifo (min–max) | nolifo ÷ async | A/A async (largest) | A/A nolifo (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 29.18 ms (28.16 ms–29.18 ms) | 29.18 ms (28.16 ms–29.18 ms) | 1.000 | 1.036 | 1.036 | within A/A |

### w1 p999_us

| clients | async (min–max) | nolifo (min–max) | nolifo ÷ async | A/A async (largest) | A/A nolifo (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 46.08 ms (46.08 ms–48.13 ms) | 47.10 ms (46.08 ms–48.13 ms) | 1.022 | 1.044 | 1.044 | within A/A |

### w1 server_cpu_run_us per request

| clients | async | nolifo | nolifo ÷ async |
|---|---|---|---|
| 2000 | 19.1 µs | 18.9 µs | 0.987 |

### w1 server_csw_run per request

| clients | async | nolifo | nolifo ÷ async |
|---|---|---|---|
| 2000 | 0.127 | 0.139 | 1.097 |

### w1 latency shape (merged histograms)

| clients | side | per second | p50 | p90 | p99 | p99.9 | p99 ÷ p50 |
|---|---|---|---|---|---|---|---|
| 2000 | async | 218,616 | 6.53 ms | 17.92 ms | 29.18 ms | 46.08 ms | 4.47 |
| 2000 | noclose | 222,304 | 6.78 ms | 16.90 ms | 27.14 ms | 44.03 ms | 4.00 |
| 2000 | nolifo | 218,449 | 6.53 ms | 17.92 ms | 29.18 ms | 48.13 ms | 4.47 |

### w1 per client, per request (medians of rounds)

| clients | side | client min ÷ p50 | client p1 ÷ p50 | client max ÷ p50 | server csw | server nivcsw | server CPU µs | server runnable µs | server P-core | load csw | load nivcsw | load CPU µs | load runnable µs | load P-core |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 2000 | async | 0.962 | 0.961 | 1.046 | 0.127 | 0.127 | 19.1 | 0.2 | 13% | 0.120 | 0.120 | 10.2 | 0.1 | 9% |
| 2000 | noclose | 0.946 | 0.962 | 1.026 | 0.065 | 0.065 | 17.9 | 0.2 | 10% | 0.060 | 0.060 | 10.7 | 0.0 | 8% |
| 2000 | nolifo | 0.959 | 0.961 | 1.046 | 0.139 | 0.139 | 18.9 | 0.2 | 14% | 0.120 | 0.120 | 10.3 | 0.1 | 9% |

### rounds with refused clients or failures

| load | clients | server | rounds | connect_failures (median) | failed |
|---|---|---|---|---|---|
