
## w4 against async

### w1 per_second

| clients | async (min–max) | w4 (min–max) | w4 ÷ async | A/A async (largest) | A/A w4 (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 219,047 (218,034–219,742) | 213,813 (213,296–214,393) | 0.976 | 1.008 | 1.004 | difference |

### w1 p99_us

| clients | async (min–max) | w4 (min–max) | w4 ÷ async | A/A async (largest) | A/A w4 (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 29.18 ms (29.18 ms–29.18 ms) | 38.91 ms (37.89 ms–39.94 ms) | 1.333 | 1.000 | 1.054 | difference |

### w1 p999_us

| clients | async (min–max) | w4 (min–max) | w4 ÷ async | A/A async (largest) | A/A w4 (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 47.10 ms (44.03 ms–48.13 ms) | 44.03 ms (44.03 ms–46.08 ms) | 0.935 | 1.093 | 1.047 | within A/A |

### w1 server_cpu_run_us per request

| clients | async | w4 | w4 ÷ async |
|---|---|---|---|
| 2000 | 19.0 µs | 15.7 µs | 0.828 |

### w1 server_csw_run per request

| clients | async | w4 | w4 ÷ async |
|---|---|---|---|
| 2000 | 0.129 | 0.168 | 1.298 |

## ui against async

### w1 per_second

| clients | async (min–max) | ui (min–max) | ui ÷ async | A/A async (largest) | A/A ui (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 219,047 (218,034–219,742) | 218,741 (217,612–219,646) | 0.999 | 1.008 | 1.009 | within A/A |

### w1 p99_us

| clients | async (min–max) | ui (min–max) | ui ÷ async | A/A async (largest) | A/A ui (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 29.18 ms (29.18 ms–29.18 ms) | 29.18 ms (29.18 ms–30.21 ms) | 1.000 | 1.000 | 1.035 | within A/A |

### w1 p999_us

| clients | async (min–max) | ui (min–max) | ui ÷ async | A/A async (largest) | A/A ui (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 47.10 ms (44.03 ms–48.13 ms) | 47.10 ms (46.08 ms–48.13 ms) | 1.000 | 1.093 | 1.044 | within A/A |

### w1 server_cpu_run_us per request

| clients | async | ui | ui ÷ async |
|---|---|---|---|
| 2000 | 19.0 µs | 19.1 µs | 1.004 |

### w1 server_csw_run per request

| clients | async | ui | ui ÷ async |
|---|---|---|---|
| 2000 | 0.129 | 0.129 | 0.993 |

### w1 latency shape (merged histograms)

| clients | side | per second | p50 | p90 | p99 | p99.9 | p99 ÷ p50 |
|---|---|---|---|---|---|---|---|
| 2000 | async | 219,047 | 6.53 ms | 17.92 ms | 29.18 ms | 46.08 ms | 4.47 |
| 2000 | w4 | 213,813 | 3.39 ms | 31.23 ms | 37.89 ms | 44.03 ms | 11.17 |
| 2000 | ui | 218,741 | 6.53 ms | 17.92 ms | 29.18 ms | 48.13 ms | 4.47 |

### w1 per client, per request (medians of rounds)

| clients | side | client min ÷ p50 | client p1 ÷ p50 | client max ÷ p50 | server csw | server nivcsw | server CPU µs | server runnable µs | server P-core | load csw | load nivcsw | load CPU µs | load runnable µs | load P-core |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 2000 | async | 0.956 | 0.961 | 1.048 | 0.129 | 0.129 | 19.0 | 0.2 | 13% | 0.120 | 0.120 | 10.1 | 0.0 | 9% |
| 2000 | w4 | 0.910 | 0.922 | 1.060 | 0.168 | 0.168 | 15.7 | 0.2 | 20% | 0.211 | 0.211 | 10.1 | 0.1 | 9% |
| 2000 | ui | 0.958 | 0.961 | 1.050 | 0.129 | 0.129 | 19.1 | 0.2 | 13% | 0.119 | 0.119 | 10.2 | 0.1 | 9% |

### rounds with refused clients or failures

| load | clients | server | rounds | connect_failures (median) | failed |
|---|---|---|---|---|---|
