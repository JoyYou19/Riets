# Corelamo

Corelamo is a search database written in Rust. You store JSON documents in it and search them over an HTTP API.

- Full-text search with typo tolerance, phrases, wildcards and synonyms
- Filters, sorting and highlighting
- Semantic (vector) search with built-in embedding models
- Users, roles and token login, on by default
- Full and incremental backups
- Prometheus metrics

> Corelamo is at an early stage (0.1). The API and file formats may still change between versions, so keep backups of your data.

## Install

macOS and Linux:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/JoyYou19/Riets/releases/latest/download/corelamo-installer.sh | sh
```

Windows (PowerShell):

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/JoyYou19/Riets/releases/latest/download/corelamo-installer.ps1 | iex"
```

You can also download an archive from the [Releases page](https://github.com/JoyYou19/Riets/releases), or build from source with a recent stable Rust:

```sh
git clone https://github.com/JoyYou19/Riets.git
cd Riets
cargo build --release
./target/release/corelamo
```

## Quick start

**1. Start the server**

```sh
corelamo
```

It listens on `http://127.0.0.1:6006` and stores its data in `./corelamo-data`, inside the folder you start it from. Use `--root-path <path>` to choose another place.

On the first start it prints a password for the user `corelamo`. It is shown only once, so save it.

**2. Log in** (in a second terminal)

```sh
curl -s -X POST http://127.0.0.1:6006/api/login \
  -d '{"username": "corelamo", "password": "YOUR_PASSWORD"}'
```

Copy the value of `data.token` from the answer. It is valid for 24 hours, or until the server restarts:

```sh
TOKEN="paste-the-token-here"
```

**3. Create a database**

```sh
curl -s -X POST http://127.0.0.1:6006/api/databases/movies/create-database \
  -H "X-Corelamo-Key: $TOKEN"
```

A new database already knows the fields `id`, `title`, `body` and `year`. To define your own, see [Document schema](docs/policy.md).

**4. Add documents**

```sh
curl -s -X POST http://127.0.0.1:6006/api/databases/movies/insert \
  -H "X-Corelamo-Key: $TOKEN" \
  -d '[{"id": "1", "title": "Dune", "year": 2021}, {"id": "2", "title": "Arrival", "year": 2016}]'
```

**5. Search**

```sh
curl -s -X POST http://127.0.0.1:6006/api/databases/movies/search \
  -H "X-Corelamo-Key: $TOKEN" \
  -d '{"query": "dune", "filters": {"year": ">=2000"}}'
```

## Good to know

- **Network access:** by default only your own computer can connect. `--host 0.0.0.0` opens it to the network. Corelamo speaks plain HTTP, so put it behind a reverse proxy with HTTPS and keep `auth` on.
- **Durability:** by default Corelamo does not force every write to disk, so a power failure can lose the most recent writes. Set `sync_mode = "SyncEach"` in the [database config](docs/config.md) for safer, slower writes.
- **Semantic search:** embedding models are large and are downloaded separately from the program.

## Documentation

- [HTTP commands](docs/commands.md)
- [Search](docs/search.md)
- [Document schema (policy)](docs/policy.md)
- [Synonym dictionary](docs/dictionary.md)
- [Server settings](docs/settings.md)
- [Database config](docs/config.md)

## Contributing and security

See [CONTRIBUTING.md](CONTRIBUTING.md). Please report security problems privately, as described in [SECURITY.md](SECURITY.md).

## License

Corelamo is licensed under [AGPL-3.0-only](LICENSE).
