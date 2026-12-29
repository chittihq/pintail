# commerce-production-v1 — ci profile

Run: 2026-12-29T04:43:31.478Z → 2026-12-29T04:44:20.211Z. Engines: mysql, pintail. Scale: 0.01.

## Phase: cold

| Query | Engine | Status | Median ms | p95 ms |
|---|---|---|---:|---:|
| q01-tenant-revenue | mysql | ok | 57.6 | 434.4 |
| q01-tenant-revenue | pintail | ok | 3.5 | 26.1 |
| q02-customer-history | mysql | ok | 0.9 | 3.1 |
| q02-customer-history | pintail | ok | 4.6 | 11.5 |
| q03-fulfillment-backlog | mysql | ok | 1.2 | 2.8 |
| q03-fulfillment-backlog | pintail | ok | 2.1 | 5.5 |
| q04-inventory-risk | mysql | ok | 0.8 | 3.4 |
| q04-inventory-risk | pintail | ok | 4.1 | 4.7 |
| q05-payment-failures | mysql | ok | 66.5 | 91.8 |
| q05-payment-failures | pintail | ok | 3.1 | 39.4 |
| q06-refund-rate | mysql | ok | 907.0 | 1030.7 |
| q06-refund-rate | pintail | ok | 58.1 | 58.7 |
| q07-product-performance | mysql | ok | 962.6 | 1053.2 |
| q07-product-performance | pintail | ok | 168.2 | 169.2 |
| q08-regional-cohorts | mysql | ok | 277.1 | 361.7 |
| q08-regional-cohorts | pintail | ok | 503.6 | 589.0 |
| q09-order-lifecycle | mysql | ok | 201.2 | 235.3 |
| q09-order-lifecycle | pintail | ok | 280.6 | 289.3 |
| q10-wide-operational-join | mysql | ok | 614.3 | 834.0 |
| q10-wide-operational-join | pintail | ok | 25.8 | 35.2 |
| q11-dormant-customers | mysql | ok | 7.6 | 36.1 |
| q11-dormant-customers | pintail | ok | 4.1 | 4.9 |
| q12-per-customer-revenue | mysql | ok | 7.5 | 15.6 |
| q12-per-customer-revenue | pintail | ok | 2.4 | 6.3 |
