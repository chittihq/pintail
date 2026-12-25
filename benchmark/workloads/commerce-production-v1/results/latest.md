# commerce-production-v1 — ci profile

Run: 2026-12-25T01:52:00.427Z → 2026-12-25T01:54:27.765Z. Engines: mysql, pintail. Scale: 0.01.

## Phase: cold

| Query | Engine | Status | Median ms | p95 ms |
|---|---|---|---:|---:|
| q01-tenant-revenue | mysql | ok | 149.2 | 1115.7 |
| q01-tenant-revenue | pintail | ok | 14.6 | 189.5 |
| q02-customer-history | mysql | ok | 7.6 | 20.2 |
| q02-customer-history | pintail | ok | 42.9 | 49.4 |
| q03-fulfillment-backlog | mysql | ok | 16.0 | 28.9 |
| q03-fulfillment-backlog | pintail | ok | 9.0 | 30.3 |
| q04-inventory-risk | mysql | ok | 6.8 | 12.6 |
| q04-inventory-risk | pintail | ok | 20.0 | 32.5 |
| q05-payment-failures | mysql | ok | 170.0 | 490.7 |
| q05-payment-failures | pintail | ok | 27.0 | 166.0 |
| q06-refund-rate | mysql | ok | 3287.6 | 5949.9 |
| q06-refund-rate | pintail | ok | 496.4 | 502.6 |
| q07-product-performance | mysql | ok | 2459.0 | 3116.4 |
| q07-product-performance | pintail | ok | 467.9 | 469.0 |
| q08-regional-cohorts | mysql | ok | 552.2 | 922.2 |
| q08-regional-cohorts | pintail | ok | 1083.4 | 1096.3 |
| q09-order-lifecycle | mysql | ok | 419.5 | 474.6 |
| q09-order-lifecycle | pintail | ok | 596.1 | 603.1 |
| q10-wide-operational-join | mysql | ok | 1039.0 | 1371.9 |
| q10-wide-operational-join | pintail | ok | 114.3 | 123.6 |
| q11-dormant-customers | mysql | ok | 28.5 | 80.3 |
| q11-dormant-customers | pintail | ok | 19.3 | 27.4 |
| q12-per-customer-revenue | mysql | ok | 24.3 | 32.0 |
| q12-per-customer-revenue | pintail | ok | 9.5 | 25.5 |
