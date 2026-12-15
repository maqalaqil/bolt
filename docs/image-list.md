# List and tag local images through the Docker CLI

With [Bolt serving a private socket](api.md#use-the-docker-cli), list downloaded and imported tags without pulling anything.

```sh
socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
docker -H "unix://$socket" image ls --format '{{.Repository}}:{{.Tag}}  {{.ID}}'
docker -H "unix://$socket" image ls --filter 'reference=local:*' --quiet --no-trunc
```

`GET /images/json` groups matching tags in `RepoTags` by the [immutable local image ID](registry.md#image-settings-and-identity). The `Containers` count includes all records in this daemon that reference that ID, even if a tag has changed since the container was created. A deferred pull appears only after it has published the local tag. Use `bolt images` for exact local names when a tag does not follow Docker naming conventions.

- `reference` accepts a local name, a repository with its tag, or a pattern containing one `*`. Multiple patterns are alternatives. For example, `local` matches both `local:demo` and `local:test`. A matching image lists only the tags that passed the filter.
- `dangling=true` returns an empty array. Only tagged images are available. `all=1` lists the same images because Bolt has no intermediate build stages.
- Use the [same filter encoding as container lists](api.md#names-and-list-filters). Unknown filters, invalid patterns and requests for shared byte counts return HTTP 400.

The store does not record upstream creation dates or image sizes. These fields are absent in the response. Docker may show a default date or zero bytes in unformatted output. The example above displays only known fields.

To bound work on the API thread, the list request scans at most 256 tag files and allows up to 2 MiB of matching reference metadata. Exceeding either limit returns HTTP 500 without a partial list. Use `bolt images` for larger stores or inspect an individual tag.

## Tag a local image

With the same socket and the [imported Alpine image](api.md#use-the-docker-cli), choose a fresh name such as `worker`. Omitting the destination tag creates `worker:latest`.

```sh
docker -H "unix://$socket" image tag local:demo worker
docker -H "unix://$socket" image tag worker:latest worker:review
docker -H "unix://$socket" image inspect --format '{{.Id}}' worker:review
docker -H "unix://$socket" run --rm --pull never --network none worker /bin/echo tagged
```

Both new names pin the same image ID, files and startup settings. Replacing `local:demo` later leaves both aliases unchanged. Tagging stays offline and never overwrites an existing tag or a pending download.

When the Docker API receives a bare name such as `worker` for inspect, container creation, tagging or an `ancestor` filter, an exact local name takes precedence. An exact pending download also blocks fallback. Otherwise Bolt can use an already downloaded `worker:latest`. Specify `worker:latest` explicitly to select it when both names exist. [Native Bolt tagging](registry.md#tag-a-local-image) uses the exact names you supply.

`POST /images/{source}/tag?repo=worker&tag=review` returns HTTP 201 on success. Use a single lowercase repository component. Bolt accepts Docker’s `docker.io/library/` prefix and rejects other registry or namespace paths. The complete local name, including the colon and tag, must fit in 128 ASCII characters.

Tagging, inspecting and creating a container also accept a local image ID or an unambiguous prefix of 12 to 64 hexadecimal digits, optionally prefixed with `sha256:`. An ID lookup scans all local tags under the same limits as the list request. Multiple tags for one ID count as one match. Inspecting by ID returns all matching local names in `RepoTags`. Inspecting by name returns the matched name, including an implicit `:latest` when applicable.

Invalid names or options return HTTP 400. A missing or pending source returns 404. An ambiguous ID or occupied destination returns 409. If another writer holds the destination lock, Bolt returns 503 so the client can retry.
