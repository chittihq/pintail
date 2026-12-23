# commerce-production-v1 — ci profile

Run: 2026-12-23T04:18:17.302Z → 2026-12-23T04:19:31.922Z. Engines: mysql, pintail. Scale: 0.01.

## Phase: cold

| Query | Engine | Status | Median ms | p95 ms |
|---|---|---|---:|---:|
| q01-tenant-revenue | mysql | ok | 79.2 | 715.3 |
| q01-tenant-revenue | pintail | ok | 4.2 | 55.1 |
| q02-customer-history | mysql | ok | 1.6 | 4.2 |
| q02-customer-history | pintail | ok | 5.8 | 12.8 |
| q03-fulfillment-backlog | mysql | ok | 1.7 | 4.1 |
| q03-fulfillment-backlog | pintail | ok | 2.6 | 5.7 |
| q04-inventory-risk | mysql | ok | 2.5 | 4.7 |
| q04-inventory-risk | pintail | ok | 5.0 | 6.3 |
| q05-payment-failures | mysql | ok | 109.4 | 256.8 |
| q05-payment-failures | pintail | ok | 6.3 | 79.7 |
| q06-refund-rate | mysql | ok | 1818.2 | 2047.6 |
| q06-refund-rate | pintail | ok | 193.5 | 225.5 |
| q07-product-performance | mysql | ok | 2037.6 | 2078.3 |
| q07-product-performance | pintail | ok | 358.7 | 459.8 |
| q08-regional-cohorts | mysql | ok | 568.6 | 1306.4 |
| q08-regional-cohorts | pintail | ok | 1066.9 | 1409.0 |
| q09-order-lifecycle | mysql | ok | 413.2 | 425.3 |
| q09-order-lifecycle | pintail | ok | 516.1 | 590.7 |
| q10-wide-operational-join | mysql | ok | 1094.3 | 1870.0 |
| q10-wide-operational-join | pintail | ok | 46.4 | 65.6 |
| q11-dormant-customers | mysql | ok | 21.3 | 57.4 |
| q11-dormant-customers | pintail | ok | 10.8 | 21.5 |
| q12-per-customer-revenue | mysql | ok | 13.5 | 30.6 |
| q12-per-customer-revenue | pintail | ok | 5.8 | 16.8 |
