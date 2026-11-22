# M0e — Bugsink and VictoriaLogs memory

**Decision.** Keep Bugsink at 512 MiB and VictoriaLogs at 384 MiB as M7 starting limits. The short ingestion test fits. Measure peak cgroup usage, readiness, query load and disk growth over the planned day on the deployment VM.

## Run

On arm64 Linux, Docker reported the cgroupfs driver with cgroup v1. The inherited test containers ran Bugsink with a local test project and VictoriaLogs with a local JSON-line endpoint. `docker inspect` reported limits of 536870912 and 402653184 bytes. Images were `bugsink/bugsink:latest` (digest prefix `d19378dc3ad8`) and `victoriametrics/victoria-logs:latest` (digest prefix `ee4e820cac37`).

`python3 observe.py` sent 300 synthetic Sentry envelopes to Bugsink and 300 synthetic log records to VictoriaLogs in 15 batches, with concurrent ingestion over roughly 14 seconds. The repeat, `python3 observe-cgroup.py`, sampled `/sys/fs/cgroup/memory/memory.usage_in_bytes` inside each container's mount namespace and measured the same workload after the services had warmed up.

| MiB | Bugsink | VictoriaLogs |
| --- | ---: | ---: |
| First run idle, summed process RSS | 545.67 | 39.98 |
| First run max sampled, summed process RSS | 610.71 | 55.91 |
| Repeat idle, cgroup usage | 386.25 | 20.15 |
| Repeat max sampled, cgroup usage | 386.79 | 23.37 |
| Repeat post-ingest, cgroup usage | 386.79 | 23.15 |

Both runs recorded `Bugsink HTTP statuses {200: 300}`, `VictoriaLogs HTTP statuses {200: 15}` and a VictoriaLogs query count of 300 for the run's label. `docker stats --no-stream` returned `0B / 0B` for both containers in this environment. Summing `docker top ... -eo pid,comm,rss` counts shared pages for each process, which explains why the Bugsink sum can exceed the container cap. Use the sampled cgroup figures for sizing. Both containers showed `restart=0 oom=false`.

The Bugsink image's health check queried port 8000 and received connection refused. The fixture changed Bugsink's listener to port 28982, where ingestion succeeded. Use the default internal port or match the health check to the configured listener. Both observability test containers were removed with `docker rm -f -v`. [Bugsink Docker settings](https://www.bugsink.com/docs/settings/)
