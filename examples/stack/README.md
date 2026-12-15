# A persistent counter in three containers

The `init` job creates a SQLite database on a named volume. Once it succeeds, `worker` increments the counter every second and `web` reads it through a read-only database connection. A single port on the Linux host's loopback interface serves the result.

All three services share one image. Its Dockerfile sets `ENTRYPOINT` to run `python3 -u /counter.py` and `CMD` to `["web"]`. The web service uses both defaults. The other services set `command` to `["init"]` or `["worker"]`, which replaces only the default argument.

Run these commands from this directory with [BuildKit and crane](../../docs/build.md) available. The builder needs access to the pinned Python base image on the first build.

```sh
bolt compose up --build --wait --wait-timeout 30
bolt compose ps
curl -fsS http://127.0.0.1:18080/
sleep 2
curl -fsS http://127.0.0.1:18080/
bolt compose exec -T -w /data worker /bin/ls -l counter.db
bolt compose logs
bolt compose down
```

The worker records a heartbeat in its own scratch layer after each committed update. The web server starts after the first heartbeat. Its check requests the counter over HTTP. `--wait` returns once both services are healthy. Each allows three retries after a nonzero exit. An unhealthy result alone leaves the process running.

The exec command lists the SQLite file in the running worker’s mounted volume. Both requests return JSON such as `{"ticks": 12}`. The second value should be higher. Start the stack again with `bolt compose up --wait` to see the counter resume from the saved value. Run `bolt compose down` when finished. The named volume survives shutdown.

With the stack stopped, run `python3 check.py` to automate the build, readiness checks, HTTP requests without retries, a read-only SQLite query inside the worker, restart and port cleanup in a temporary Bolt store. BuildKit retains its own cache.

For comparison, stop the Bolt stack and run `docker compose build init`, then `docker compose up --pull never -d` from this directory. Docker uses a separate volume. Stop it with `docker compose down`.

This local demo uses Python's built-in HTTP server. Keep it on localhost.
