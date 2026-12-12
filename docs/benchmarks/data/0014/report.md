
### w1 per_second

| clients | threads (min–max) | async (min–max) | async ÷ threads | A/A threads (largest) | A/A async (largest) | verdict |
|---|---|---|---|---|---|---|
| 1 | 61,277 (59,958–61,754) | 53,376 (53,192–53,621) | 0.871 | 1.025 | 1.007 | difference |
| 16 | 209,840 (205,269–216,341) | 201,686 (197,885–208,638) | 0.961 | 1.054 | 1.052 | within A/A |
| 64 | 215,480 (214,238–216,332) | 211,499 (210,467–212,171) | 0.982 | 1.010 | 1.008 | difference |
| 512 | 214,561 (211,259–216,201) | 214,929 (212,747–216,068) | 1.002 | 1.023 | 1.011 | within A/A |
| 2000 | 172,000 (169,783–175,254) | 213,200 (209,777–214,092) | 1.240 | 1.032 | 1.021 | difference |
| 10000 | – | 110,189 (96,618–123,980) | – | – | 1.283 | – |

### w1 p99_us

| clients | threads (min–max) | async (min–max) | async ÷ threads | A/A threads (largest) | A/A async (largest) | verdict |
|---|---|---|---|---|---|---|
| 1 | 0.02 ms (0.02 ms–0.03 ms) | 0.03 ms (0.03 ms–0.03 ms) | 1.250 | 1.083 | 1.033 | difference |
| 16 | 0.15 ms (0.14 ms–0.16 ms) | 0.15 ms (0.14 ms–0.16 ms) | 1.000 | 1.171 | 1.114 | within A/A |
| 64 | 0.53 ms (0.53 ms–0.53 ms) | 0.59 ms (0.59 ms–0.59 ms) | 1.121 | 1.000 | 1.000 | difference |
| 512 | 6.02 ms (5.76 ms–6.53 ms) | 6.78 ms (6.78 ms–7.04 ms) | 1.128 | 1.089 | 1.038 | difference |
| 2000 | 12.54 ms (12.54 ms–13.57 ms) | 26.11 ms (16.90 ms–29.18 ms) | 2.082 | 1.082 | 1.667 | difference |
| 10000 | – | 589.82 ms (417.79 ms–770.05 ms) | – | – | 1.843 | – |

### w1 p999_us

| clients | threads (min–max) | async (min–max) | async ÷ threads | A/A threads (largest) | A/A async (largest) | verdict |
|---|---|---|---|---|---|---|
| 1 | 0.03 ms (0.03 ms–0.03 ms) | 0.04 ms (0.04 ms–0.04 ms) | 1.167 | 1.000 | 1.057 | difference |
| 16 | 0.23 ms (0.20 ms–0.33 ms) | 0.19 ms (0.18 ms–0.23 ms) | 0.810 | 1.491 | 1.267 | within A/A |
| 64 | 0.75 ms (0.72 ms–0.75 ms) | 0.85 ms (0.82 ms–0.88 ms) | 1.128 | 1.044 | 1.078 | difference |
| 512 | 9.73 ms (8.96 ms–11.01 ms) | 10.50 ms (10.50 ms–11.52 ms) | 1.079 | 1.229 | 1.098 | within A/A |
| 2000 | 14.08 ms (13.57 ms–16.90 ms) | 44.03 ms (29.18 ms–50.18 ms) | 3.127 | 1.245 | 1.509 | difference |
| 10000 | – | 1605.63 ms (1081.34 ms–2424.83 ms) | – | – | 1.721 | – |

### w1 server_cpu_run_us per request

| clients | threads | async | async ÷ threads |
|---|---|---|---|
| 1 | 7.0 µs | 8.4 µs | 1.204 |
| 16 | 14.9 µs | 15.1 µs | 1.008 |
| 64 | 18.0 µs | 17.7 µs | 0.988 |
| 512 | 19.0 µs | 18.7 µs | 0.986 |
| 2000 | 19.8 µs | 18.5 µs | 0.936 |
| 10000 | – | 16.3 µs | – |

### w1 server_csw_run per request

| clients | threads | async | async ÷ threads |
|---|---|---|---|
| 1 | 1.002 | 1.035 | 1.033 |
| 16 | 1.089 | 0.486 | 0.447 |
| 64 | 1.061 | 0.209 | 0.197 |
| 512 | 1.045 | 0.098 | 0.094 |
| 2000 | 1.061 | 0.110 | 0.104 |
| 10000 | – | 0.474 | – |

### w2 per_second

| clients | threads (min–max) | async (min–max) | async ÷ threads | A/A threads (largest) | A/A async (largest) | verdict |
|---|---|---|---|---|---|---|
| 1 | 367 (324–408) | 373 (324–404) | 1.017 | 1.244 | 1.234 | within A/A |
| 16 | 2,869 (2,734–2,980) | 2,881 (2,836–2,974) | 1.004 | 1.084 | 1.049 | within A/A |
| 64 | 8,749 (8,554–9,002) | 9,022 (8,762–9,280) | 1.031 | 1.052 | 1.056 | within A/A |
| 512 | 27,344 (25,011–28,193) | 24,590 (24,179–26,355) | 0.899 | 1.127 | 1.090 | within A/A |
| 2000 | 19,572 (19,200–19,874) | 21,176 (20,670–23,484) | 1.082 | 1.033 | 1.136 | within A/A |
| 10000 | – | 18,628 (18,052–19,746) | – | – | 1.094 | – |

### w2 p99_us

| clients | threads (min–max) | async (min–max) | async ÷ threads | A/A threads (largest) | A/A async (largest) | verdict |
|---|---|---|---|---|---|---|
| 1 | 4.03 ms (4.03 ms–4.22 ms) | 4.13 ms (4.03 ms–4.99 ms) | 1.024 | 1.048 | 1.238 | within A/A |
| 16 | 11.52 ms (8.45 ms–12.54 ms) | 12.29 ms (8.45 ms–14.08 ms) | 1.067 | 1.485 | 1.667 | within A/A |
| 64 | 26.62 ms (26.11 ms–27.14 ms) | 26.11 ms (25.09 ms–27.14 ms) | 0.981 | 1.039 | 1.082 | within A/A |
| 512 | 39.94 ms (37.89 ms–41.98 ms) | 43.01 ms (41.98 ms–44.03 ms) | 1.077 | 1.108 | 1.049 | within A/A |
| 2000 | 132.10 ms (129.02 ms–135.17 ms) | 112.64 ms (112.64 ms–116.74 ms) | 0.853 | 1.048 | 1.036 | difference |
| 10000 | – | 573.44 ms (540.67 ms–606.21 ms) | – | – | 1.121 | – |

### w2 p999_us

| clients | threads (min–max) | async (min–max) | async ÷ threads | A/A threads (largest) | A/A async (largest) | verdict |
|---|---|---|---|---|---|---|
| 1 | 20.99 ms (19.97 ms–20.99 ms) | 18.94 ms (15.10 ms–20.99 ms) | 0.902 | 1.051 | 1.390 | within A/A |
| 16 | 28.16 ms (27.14 ms–29.18 ms) | 28.16 ms (27.14 ms–28.16 ms) | 1.000 | 1.075 | 1.038 | within A/A |
| 64 | 30.21 ms (29.18 ms–31.23 ms) | 31.23 ms (29.18 ms–32.26 ms) | 1.034 | 1.070 | 1.105 | within A/A |
| 512 | 46.08 ms (41.98 ms–50.18 ms) | 47.10 ms (44.03 ms–50.18 ms) | 1.022 | 1.195 | 1.140 | within A/A |
| 2000 | 143.36 ms (135.17 ms–167.94 ms) | 120.83 ms (116.74 ms–143.36 ms) | 0.843 | 1.171 | 1.228 | within A/A |
| 10000 | – | 606.21 ms (540.67 ms–737.28 ms) | – | – | 1.364 | – |

### w2 server_cpu_run_us per request

| clients | threads | async | async ÷ threads |
|---|---|---|---|
| 1 | 294.2 µs | 337.2 µs | 1.146 |
| 16 | 113.3 µs | 109.1 µs | 0.962 |
| 64 | 86.2 µs | 68.2 µs | 0.792 |
| 512 | 53.2 µs | 46.4 µs | 0.871 |
| 2000 | 79.8 µs | 50.8 µs | 0.637 |
| 10000 | – | 51.7 µs | – |

### w2 server_csw_run per request

| clients | threads | async | async ÷ threads |
|---|---|---|---|
| 1 | 7.178 | 9.031 | 1.258 |
| 16 | 3.135 | 2.199 | 0.701 |
| 64 | 2.646 | 0.889 | 0.336 |
| 512 | 2.551 | 0.473 | 0.185 |
| 2000 | 2.687 | 0.491 | 0.183 |
| 10000 | – | 0.357 | – |

### w2 largest_batch

| clients | threads (min–max) | async (min–max) | async ÷ threads | A/A threads (largest) | A/A async (largest) | verdict |
|---|---|---|---|---|---|---|
| 1 | 1 (1–1) | 1 (1–1) | 1.000 | 1.000 | 1.000 | within A/A |
| 16 | 16 (16–16) | 16 (16–16) | 1.000 | 1.000 | 1.000 | within A/A |
| 64 | 64 (64–64) | 64 (64–64) | 1.000 | 1.000 | 1.000 | within A/A |
| 512 | 128 (128–128) | 128 (128–128) | 1.000 | 1.000 | 1.000 | within A/A |
| 2000 | 128 (128–128) | 128 (128–128) | 1.000 | 1.000 | 1.000 | within A/A |
| 10000 | – | 128 (128–128) | – | – | 1.000 | – |

### w2 mean batch (engine commits ÷ batches)

| clients | threads | async |
|---|---|---|
| 1 | 1.0 | 1.0 |
| 16 | 8.0 | 8.0 |
| 64 | 32.3 | 32.2 |
| 512 | 127.1 | 127.0 |
| 2000 | 126.7 | 126.9 |
| 10000 | – | 126.7 |

### w3 server memory per idle connection (KB)

| clients | threads | async | async ÷ threads |
|---|---|---|---|
| 1 | -8.0 | 72.0 | -9.000 |
| 16 | 28.0 | 28.0 | 1.000 |
| 64 | 26.1 | 21.4 | 0.818 |
| 512 | 26.8 | 19.0 | 0.709 |
| 2000 | 26.8 | 18.8 | 0.701 |
| 10000 | None | 10.9928 | – |

### rounds with refused clients or failures

| load | clients | server | rounds | connect_failures (median) | failed |
|---|---|---|---|---|---|
| w1 | 10000 | threads | 8 | 0 | load generator timed out |
| w2 | 10000 | async | 8 | 0 | load generator timed out |
| w2 | 10000 | threads | 8 | 0 | load generator timed out |
| w3 | 10000 | async | 8 | 0 |  |
| w3 | 10000 | threads | 8 | 0 | load generator timed out |
