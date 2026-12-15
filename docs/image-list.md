# List local images through the Docker CLI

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
