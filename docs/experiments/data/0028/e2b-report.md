
## lg2 against async

### w1 per_second

| clients | async (min–max) | lg2 (min–max) | lg2 ÷ async | A/A async (largest) | A/A lg2 (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 218,076 (216,100–220,060) | 233,182 (232,068–233,708) | 1.069 | 1.018 | 1.007 | difference |

### w1 p99_us

| clients | async (min–max) | lg2 (min–max) | lg2 ÷ async | A/A async (largest) | A/A lg2 (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 28.67 ms (28.16 ms–29.18 ms) | 61.44 ms (60.42 ms–62.46 ms) | 2.143 | 1.036 | 1.034 | difference |

### w1 p999_us

| clients | async (min–max) | lg2 (min–max) | lg2 ÷ async | A/A async (largest) | A/A lg2 (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 48.13 ms (46.08 ms–50.18 ms) | 75.78 ms (71.68 ms–75.78 ms) | 1.574 | 1.089 | 1.057 | difference |

### w1 server_cpu_run_us per request

| clients | async | lg2 | lg2 ÷ async |
|---|---|---|---|
| 2000 | 18.9 µs | 17.6 µs | 0.929 |

### w1 server_csw_run per request

| clients | async | lg2 | lg2 ÷ async |
|---|---|---|---|
| 2000 | 0.128 | 0.274 | 2.142 |

## lg_bg against async

### w1 per_second

| clients | async (min–max) | lg_bg (min–max) | lg_bg ÷ async | A/A async (largest) | A/A lg_bg (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 218,076 (216,100–220,060) | 183,764 (167,727–191,713) | 0.843 | 1.018 | 1.143 | difference |

### w1 p99_us

| clients | async (min–max) | lg_bg (min–max) | lg_bg ÷ async | A/A async (largest) | A/A lg_bg (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 28.67 ms (28.16 ms–29.18 ms) | 26.11 ms (23.04 ms–33.79 ms) | 0.911 | 1.036 | 1.467 | within A/A |

### w1 p999_us

| clients | async (min–max) | lg_bg (min–max) | lg_bg ÷ async | A/A async (largest) | A/A lg_bg (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 48.13 ms (46.08 ms–50.18 ms) | 44.03 ms (33.79 ms–62.46 ms) | 0.915 | 1.089 | 1.848 | within A/A |

### w1 server_cpu_run_us per request

| clients | async | lg_bg | lg_bg ÷ async |
|---|---|---|---|
| 2000 | 18.9 µs | 17.0 µs | 0.898 |

### w1 server_csw_run per request

| clients | async | lg_bg | lg_bg ÷ async |
|---|---|---|---|
| 2000 | 0.128 | 0.724 | 5.659 |

### w1 latency shape (merged histograms)

| clients | side | per second | p50 | p90 | p99 | p99.9 | p99 ÷ p50 |
|---|---|---|---|---|---|---|---|
| 2000 | async | 218,076 | 6.53 ms | 17.92 ms | 29.18 ms | 48.13 ms | 4.47 |
| 2000 | lg2 | 233,182 | 1.82 ms | 37.89 ms | 60.42 ms | 75.78 ms | 33.12 |
| 2000 | lg_bg | 183,764 | 9.98 ms | 18.94 ms | 28.16 ms | 46.08 ms | 2.82 |

### w1 per client, per request (medians of rounds)

| clients | side | client min ÷ p50 | client p1 ÷ p50 | client max ÷ p50 | server csw | server nivcsw | server CPU µs | server runnable µs | server P-core | load csw | load nivcsw | load CPU µs | load runnable µs | load P-core |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 2000 | async | 0.962 | 0.961 | 1.042 | 0.128 | 0.128 | 18.9 | 36.4 | 35% | 0.115 | 0.115 | 10.4 | 13.9 | 58% |
| 2000 | lg2 | 0.886 | 0.927 | 1.098 | 0.274 | 0.274 | 17.6 | 26.3 | 39% | 0.049 | 0.049 | 6.3 | 7.3 | 79% |
| 2000 | lg_bg | 0.970 | 1.000 | 1.035 | 0.724 | 0.724 | 17.0 | 20.3 | 73% | 0.184 | 0.184 | 12.4 | 37.8 | 0% |

### rounds with refused clients or failures

| load | clients | server | rounds | connect_failures (median) | failed |
|---|---|---|---|---|---|
