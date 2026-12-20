# Try Grid62 on private S3 storage

The [Rust example](src/main.rs) creates an Icechunk repository, writes a
42 m elevation sample, closes the repository and reopens it. It corrects
the sample to 42.5 m and verifies both values. The two printed snapshot IDs
identify the original survey and the edit.

This unpublished package enables Icechunk 2.2.2's `s3` feature for the AWS
SDK backend. Cargo combines it with the features used by Grid62. The root
crate and its usual examples keep their existing dependencies.

## Run with a disposable Moto S3 server

From the repository root, use Bash, Docker, OpenSSL, curl, the AWS CLI and
stable Rust. This starts a fresh emulator on a loopback port, generates
dummy credentials and creates one bucket. The subshell discards the
credentials and removes the disposable server and its data on exit,
including when a command fails.

```bash
(
  set -eu
  unset AWS_PROFILE AWS_SESSION_TOKEN AWS_ENDPOINT_URL AWS_ENDPOINT_URL_S3
  export AWS_EC2_METADATA_DISABLED=true AWS_REGION=us-east-1 NO_PROXY=127.0.0.1
  AWS_ACCESS_KEY_ID=$(openssl rand -hex 10)
  AWS_SECRET_ACCESS_KEY=$(openssl rand -hex 24)
  export AWS_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY

  server=$(docker run --detach --rm --publish 127.0.0.1:9000:5000 motoserver/moto:5.2.7)
  trap 'docker stop "$server" >/dev/null' EXIT
  export GRID62_ENDPOINT=http://127.0.0.1:9000
  export GRID62_BUCKET=grid62-test GRID62_PREFIX=grid62-demo/run-1
  curl --fail --silent --show-error --retry 30 --retry-delay 1 --retry-all-errors \
    "$GRID62_ENDPOINT/" >/dev/null
  aws --endpoint-url "$GRID62_ENDPOINT" s3api create-bucket --bucket "$GRID62_BUCKET"
  cargo run --locked --manifest-path cloud/Cargo.toml
)
```

Moto exercises the repository workflow locally. Verify permissions and
conditional write support separately for your storage provider.

## Use an existing private bucket

Choose a new, empty prefix for every run. The program checks for existing
objects before creating the repository and leaves all snapshots in place.
To work with an existing repository, start at `Repository::open` and use
`World::open` with it.

| Variable | Amazon S3 example | [Cloudflare R2](https://developers.cloudflare.com/r2/api/s3/api/) example |
| --- | --- | --- |
| `GRID62_ENDPOINT` | `https://s3.us-west-2.amazonaws.com` | `https://<account-id>.r2.cloudflarestorage.com` |
| `AWS_REGION` | `us-west-2` (the bucket region) | `auto` |
| `GRID62_BUCKET` | Your private bucket name | Your private bucket name |
| `GRID62_PREFIX` | `grid62-demo/run-1` | `grid62-demo/run-1` |

Export those four variables in a fresh shell. Use the service endpoint
without a trailing slash. Icechunk adds the bucket and prefix to the
request path. The example permits plain HTTP only on a loopback address.

`S3Credentials::FromEnv` uses the AWS SDK credential chain. For S3, use a
workload role, a configured profile or credentials injected into the
environment. For R2, supply the bucket's S3 access key ID and secret
through `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`. Include
`AWS_SESSION_TOKEN` only when the credentials come with a session token.
Keep keys out of source, command history and logs.

Grant the example permission to list its prefix (`s3:ListBucket` with a
prefix condition), and read and write objects below it (`s3:GetObject` and
`s3:PutObject`). For example, limit object access to
`grid62-demo/run-1/*`. If credentials can only be scoped to a bucket,
use a dedicated test bucket with object read and write access.

```sh
cargo run --locked --manifest-path cloud/Cargo.toml
```

## Costs, writers and cleanup

- Even one sample involves metadata, snapshots and storage requests.
  Edits retain older data. Check storage, request and transfer charges
  before using a hosted bucket.
- Run one writer per demonstration prefix. Keep Icechunk's conditional
  writes enabled. Other writers can move `main` or cause a commit conflict.
  Use `read_at` with a saved snapshot ID for repeatable reads.
- The program never deletes the repository. After the last reader exits,
  inspect the exact test prefix and remove its objects with a separate
  cleanup identity. Include previous object versions and delete markers if
  bucket versioning is enabled. Revoke any temporary access you issued.
