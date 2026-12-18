
## ev7 against async

### w1 per_second

| clients | async (min–max) | ev7 (min–max) | ev7 ÷ async | A/A async (largest) | A/A ev7 (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 219,122 (216,000–220,343) | 218,753 (217,132–219,263) | 0.998 | 1.019 | 1.009 | within A/A |

### w1 p99_us

| clients | async (min–max) | ev7 (min–max) | ev7 ÷ async | A/A async (largest) | A/A ev7 (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 29.18 ms (29.18 ms–29.18 ms) | 31.23 ms (31.23 ms–32.26 ms) | 1.070 | 1.000 | 1.033 | difference |

### w1 p999_us

| clients | async (min–max) | ev7 (min–max) | ev7 ÷ async | A/A async (largest) | A/A ev7 (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 47.10 ms (46.08 ms–48.13 ms) | 49.15 ms (48.13 ms–52.22 ms) | 1.043 | 1.044 | 1.085 | within A/A |

### w1 server_cpu_run_us per request

| clients | async | ev7 | ev7 ÷ async |
|---|---|---|---|
| 2000 | 19.0 µs | 19.0 µs | 1.001 |

### w1 server_csw_run per request

| clients | async | ev7 | ev7 ÷ async |
|---|---|---|---|
| 2000 | 0.129 | 0.139 | 1.076 |

## ev1 against async

### w1 per_second

| clients | async (min–max) | ev1 (min–max) | ev1 ÷ async | A/A async (largest) | A/A ev1 (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 219,122 (216,000–220,343) | 216,075 (214,916–217,258) | 0.986 | 1.019 | 1.008 | within A/A |

### w1 p99_us

| clients | async (min–max) | ev1 (min–max) | ev1 ÷ async | A/A async (largest) | A/A ev1 (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 29.18 ms (29.18 ms–29.18 ms) | 28.16 ms (28.16 ms–29.18 ms) | 0.965 | 1.000 | 1.036 | within A/A |

### w1 p999_us

| clients | async (min–max) | ev1 (min–max) | ev1 ÷ async | A/A async (largest) | A/A ev1 (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 47.10 ms (46.08 ms–48.13 ms) | 46.08 ms (44.03 ms–46.08 ms) | 0.978 | 1.044 | 1.047 | within A/A |

### w1 server_cpu_run_us per request

| clients | async | ev1 | ev1 ÷ async |
|---|---|---|---|
| 2000 | 19.0 µs | 19.2 µs | 1.009 |

### w1 server_csw_run per request

| clients | async | ev1 | ev1 ÷ async |
|---|---|---|---|
| 2000 | 0.129 | 0.157 | 1.216 |

## gq7 against async

### w1 per_second

| clients | async (min–max) | gq7 (min–max) | gq7 ÷ async | A/A async (largest) | A/A gq7 (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 219,122 (216,000–220,343) | 218,341 (217,133–218,841) | 0.996 | 1.019 | 1.007 | within A/A |

### w1 p99_us

| clients | async (min–max) | gq7 (min–max) | gq7 ÷ async | A/A async (largest) | A/A gq7 (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 29.18 ms (29.18 ms–29.18 ms) | 27.14 ms (27.14 ms–27.14 ms) | 0.930 | 1.000 | 1.000 | difference |

### w1 p999_us

| clients | async (min–max) | gq7 (min–max) | gq7 ÷ async | A/A async (largest) | A/A gq7 (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 47.10 ms (46.08 ms–48.13 ms) | 44.03 ms (41.98 ms–44.03 ms) | 0.935 | 1.044 | 1.049 | difference |

### w1 server_cpu_run_us per request

| clients | async | gq7 | gq7 ÷ async |
|---|---|---|---|
| 2000 | 19.0 µs | 19.0 µs | 0.998 |

### w1 server_csw_run per request

| clients | async | gq7 | gq7 ÷ async |
|---|---|---|---|
| 2000 | 0.129 | 0.132 | 1.025 |

## gq61 against async

### w1 per_second

| clients | async (min–max) | gq61 (min–max) | gq61 ÷ async | A/A async (largest) | A/A gq61 (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 219,122 (216,000–220,343) | 218,582 (216,081–220,545) | 0.998 | 1.019 | 1.021 | within A/A |

### w1 p99_us

| clients | async (min–max) | gq61 (min–max) | gq61 ÷ async | A/A async (largest) | A/A gq61 (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 29.18 ms (29.18 ms–29.18 ms) | 33.79 ms (33.79 ms–33.79 ms) | 1.158 | 1.000 | 1.000 | difference |

### w1 p999_us

| clients | async (min–max) | gq61 (min–max) | gq61 ÷ async | A/A async (largest) | A/A gq61 (largest) | verdict |
|---|---|---|---|---|---|---|
| 2000 | 47.10 ms (46.08 ms–48.13 ms) | 44.03 ms (44.03 ms–46.08 ms) | 0.935 | 1.044 | 1.047 | difference |

### w1 server_cpu_run_us per request

| clients | async | gq61 | gq61 ÷ async |
|---|---|---|---|
| 2000 | 19.0 µs | 19.1 µs | 1.002 |

### w1 server_csw_run per request

| clients | async | gq61 | gq61 ÷ async |
|---|---|---|---|
| 2000 | 0.129 | 0.133 | 1.030 |

### w1 latency shape (merged histograms)

| clients | side | per second | p50 | p90 | p99 | p99.9 | p99 ÷ p50 |
|---|---|---|---|---|---|---|---|
| 2000 | async | 219,122 | 6.53 ms | 17.92 ms | 29.18 ms | 48.13 ms | 4.47 |
| 2000 | ev7 | 218,753 | 6.78 ms | 19.97 ms | 31.23 ms | 50.18 ms | 4.60 |
| 2000 | ev1 | 216,075 | 7.81 ms | 17.92 ms | 28.16 ms | 46.08 ms | 3.61 |
| 2000 | gq7 | 218,341 | 6.02 ms | 19.97 ms | 27.14 ms | 44.03 ms | 4.51 |
| 2000 | gq61 | 218,582 | 4.99 ms | 24.06 ms | 33.79 ms | 44.03 ms | 6.77 |

### w1 per client, per request (medians of rounds)

| clients | side | client min ÷ p50 | client p1 ÷ p50 | client max ÷ p50 | server csw | server nivcsw | server CPU µs | server runnable µs | server P-core | load csw | load nivcsw | load CPU µs | load runnable µs | load P-core |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 2000 | async | 0.968 | 0.961 | 1.050 | 0.129 | 0.129 | 19.0 | 0.2 | 13% | 0.120 | 0.120 | 10.1 | 0.1 | 9% |
| 2000 | ev7 | 0.957 | 0.961 | 1.055 | 0.139 | 0.139 | 19.0 | 0.2 | 13% | 0.123 | 0.123 | 10.3 | 0.1 | 9% |
| 2000 | ev1 | 0.947 | 0.961 | 1.040 | 0.157 | 0.157 | 19.2 | 0.2 | 14% | 0.138 | 0.138 | 10.5 | 0.1 | 9% |
| 2000 | gq7 | 0.956 | 0.961 | 1.049 | 0.132 | 0.132 | 19.0 | 0.2 | 13% | 0.120 | 0.120 | 10.3 | 0.0 | 9% |
| 2000 | gq61 | 0.949 | 0.961 | 1.063 | 0.133 | 0.133 | 19.1 | 0.2 | 13% | 0.123 | 0.123 | 10.1 | 0.0 | 9% |

### rounds with refused clients or failures

| load | clients | server | rounds | connect_failures (median) | failed |
|---|---|---|---|---|---|
