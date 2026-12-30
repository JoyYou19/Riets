# Corelamo

Corelamo is a new-generation, document-oriented full-text database written entirely in Rust. You put JSON documents in and search them over HTTP.

Everything runs in one process: word search, vector search and the embedding models. You don't need a separate vector store or model server.

This is version 0.1. The API and the files on disk can still change between releases, so keep backups.

Corelamo is made by [CloudPuter](https://cloudputer.com/) in Riga, Latvia.

## Install

Linux and macOS:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/JoyYou19/Corelamo/releases/latest/download/corelamo-installer.sh | sh
```

Windows:

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/JoyYou19/Corelamo/releases/latest/download/corelamo-installer.ps1 | iex"
```

Docker:

```sh
docker run -d --name corelamo -p 127.0.0.1:6006:6006 -v corelamo-data:/data ghcr.io/joyyou19/corelamo:latest
docker logs corelamo
```

The logs show the password for the first login. Your data is kept in the `corelamo-data` volume.

Plain archives are on the [releases page](https://github.com/JoyYou19/Corelamo/releases). To build it yourself, clone the repo and run `cargo build --release`. The binary ends up in `target/release/corelamo`.

## Getting started

Start the server (skip this if you use Docker):

```sh
corelamo
```

The first time you start it in a terminal, it asks a few questions, such as the port and the embedding model. Then it creates a user called `corelamo` and prints the password. You only see it once, so write it down.

By default it listens on `127.0.0.1:6006`. Your data is kept in `~/Library/Application Support/corelamo` on macOS, `~/.local/share/corelamo` on Linux and `%LOCALAPPDATA%\corelamo` on Windows. Use `--root-path` for another folder, and run `corelamo setup` to change the settings later.

Log in from another terminal:

```sh
curl -X POST http://127.0.0.1:6006/api/login \
  -d '{"username": "corelamo", "password": "YOUR_PASSWORD"}'
```

The response has a token in `data.token`. Every other request needs it:

```sh
TOKEN="paste it here"
```
You can also open http://127.0.0.1:6006 in a browser and log in there.
Create a database, add two films and search for one of them:

```sh
curl -X POST http://127.0.0.1:6006/api/databases/movies/create-database \
  -H "X-Corelamo-Key: $TOKEN"

curl -X POST http://127.0.0.1:6006/api/databases/movies/insert \
  -H "X-Corelamo-Key: $TOKEN" \
  -d '[{"id": "1", "title": "Dune", "year": 2021},
       {"id": "2", "title": "Arrival", "year": 2016}]'

curl -X POST http://127.0.0.1:6006/api/databases/movies/search \
  -H "X-Corelamo-Key: $TOKEN" \
  -d '{"query": "dune", "filters": {"year": ">=2000"}}'
```

A new database already has `id`, `title`, `body` and `year` set up. For your own fields, see [docs/policy.md](docs/policy.md).

## What it does

Queries can be plain words, phrases, wildcards, fuzzy matches, or any mix of these with `AND`, `OR` and `NOT`. You can filter, sort and highlight the results. Synonyms come from a built-in dictionary, and each database can add its own.

If you mark a text field with `"$vector": true`, Corelamo embeds it in the background and you can search it by meaning:

```json
{"query": {"vector": "how do plants make energy"}}
```

Once the documents are embedded, ordinary text queries of three words or more use the vectors too, and the two result lists are merged.

Documents can also be linked to each other, and you can follow those links or look for the shortest path between two documents. There are aggregations, full and incremental backups, users with roles, and a Prometheus endpoint at `/api/metrics`.

## Before you rely on it

- It speaks plain HTTP. If you open it to a network with `--host 0.0.0.0`, put a proxy with HTTPS in front of it and leave `auth` on.
- Writes are not forced to disk by default, so a power cut can lose the latest ones. Setting `sync_mode = "SyncEach"` in the [database config](docs/config.md) fixes that, but writes get slower.
- `total_hits` in search results is approximate.
- Vector queries can't be sorted by a field yet.
- The embedding model is downloaded the first time it's needed. The default, `bge-m3`, handles over 100 languages but is large.

## Docs

These pages describe the version in this repository, which uses JSON:

- [Search queries](docs/search.md)
- [HTTP commands](docs/commands.md)
- [Fields and analyzers](docs/policy.md)
- [Synonyms](docs/dictionary.md)
- [Server settings](docs/settings.md) and [database config](docs/config.md)

There is more about Corelamo on the CloudPuter site, including a [product overview](https://cloudputer.com/corelamo.html) and [documentation](https://cloudputer.com/corelamo-docs.html).

## Contributing

Bug reports and fixes are welcome, see [CONTRIBUTING.md](CONTRIBUTING.md). If you find a security problem, please don't open an issue. [SECURITY.md](SECURITY.md) explains how to report it privately.

## License

[AGPL-3.0](LICENSE)
