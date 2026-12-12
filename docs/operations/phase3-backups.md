# Scheduled database backups and offline restore

Database backups contain private application data. Create a private bucket for
this feature and a different bucket for public status snapshots. Use a stable
instance label and give each database a distinct label in its backup bucket.
Keep the original 32-byte instance key in separate protected storage. A new key
cannot decrypt the restored monitor and notification configuration.

## Configure the backup job

Phase 3 integration registers an optional `backup` block in the operator
settings file. This example uses the defaults for schedule and retention.

```json
{
  "backup": {
    "s3": {
      "endpoint": "https://storage.example.com",
      "bucket": "example-private-backups",
      "region": "example-1",
      "instance": "example-instance",
      "credentials_file": "/etc/status-page/backup-credentials.json"
    },
    "interval_seconds": 3600,
    "retain": 48
  }
}
```

The endpoint is a path-style S3 origin with a publicly trusted TLS certificate.
Plain HTTP is available on literal loopback addresses for local storage and
integration tests. Use a positive interval and retention count. The bucket,
region and instance names use lowercase ASCII letters, digits and hyphens.
Bucket names may also contain dots.

Set mode `0600` on the credentials file and give ownership to the service user
or root. Its JSON fields are `access_key_id`, `secret_access_key` and the
optional `session_token`. With `credentials_file` omitted, set
`AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` and, for temporary credentials,
`AWS_SESSION_TOKEN`. Restart after rotating credentials. Restrict service
credentials to these S3 permissions.

- `s3:ListBucket` on the backup bucket with `s3:prefix` restricted to
  `database-backups/example-instance/`.
- `s3:GetObject`, `s3:PutObject` and `s3:DeleteObject` on
  `database-backups/example-instance/*` in that bucket. A restore-only identity
  requires `s3:GetObject` on the same prefix.

Enable private access and choose bucket lifecycle rules that preserve verified
copies. In a versioned bucket, S3 deletion hides a current object and can leave
older physical versions billable under the provider's version lifecycle.

## Schedule, verification and retention

A run starts at service startup and at subsequent UTC interval boundaries. Each
slot uses one key such as
`database-backups/example-instance/00000000000000360000.sqlite3.gz`. A database
lock file prevents overlapping copy jobs for the data directory. An online
SQLite backup captures committed WAL data while the writer continues. The job
checks the standalone copy, compresses it as gzip, uploads with a signed SHA-256
checksum in the object metadata, and reads the whole object back to verify it.
The archive includes an encrypted instance-key proof.

Each PUT is conditional. After a restart in the same slot, the job verifies an
existing upload before accepting it. It records the checksum in a sibling
`.verified` object only after a successful read-back. Retention considers
archives with verification records and removes the oldest such pairs inside the
instance prefix. A failed transfer or checksum check leaves verified copies
available. Transient request failures get up to three attempts with backoff.
The job skips slots missed during a long run. Single PUT and restore limits are
4 GiB compressed and 16 GiB expanded.

Review old unpaired objects under the instance prefix as part of storage
maintenance. A lost upload response or interrupted verification can leave an
archive awaiting verification. A deletion interrupted after removing the
archive can leave its verification record. An unpaired object does not count
toward retention. Operator health reports the most recent verified run and
last error using only a timestamp and display-safe messages.

## Restore a verified copy

Stop the service and any command using the database. Keep the instance key file
available to the service user. Ensure the data filesystem has room for the
staged backup, the expanded database and a safety copy of the active database.
The examples below show the CLI contract wired during Phase 3 integration.

For an S3 restore, supply the archive key in the configured private bucket.
Use a copy whose `.verified` sibling exists.

```sh
status-page restore database-backups/example-instance/00000000000000360000.sqlite3.gz
```

For a local restore, supply a private file and its trusted SHA-256 digest. A raw
SQLite file created by `status-page backup PATH` and a downloaded gzip archive
are both supported. Record the raw file's digest at backup time. For a gzip
archive, obtain the digest from the corresponding `.verified` object over the
same trusted private channel. Set mode `0600` on a downloaded file before use.

```sh
status-page restore ./example.sqlite3 --sha256 "$backup_sha256"
```

Restore takes an exclusive service lock, stages the input on the data
filesystem and checks its checksum, SQLite integrity and foreign keys, schema
version and instance key. For a raw SQLite backup, the key is checked against
any sealed monitor specs and notification configuration present in the file.
Gzip backups carry a key proof even for a database with no sealed records.

SQLite recovers and checkpoints WAL on the offline active database before
replacement. If SQLite cannot take exclusive access or recover the sidecars,
resolve that condition with the service stopped and retry. Leave the WAL and
SHM alongside their matching database during recovery. The restore saves the
checkpointed prior database as `before-restore-*.sqlite3`, then atomically
renames the staged file into place. Record the reported safety copy path and its
SHA-256 before restarting. If the command reports a directory sync problem,
keep both files and resolve the storage error before restarting.

Start the service and check health, expected data and access to a restored
secret through the normal application path.

## Roll back a restore

1. Stop the service and all database users again. Keep the installed database
   and the exact `before-restore-*.sqlite3` from the restore report.
2. Restore that safety copy as a local SQLite backup with its recorded SHA-256
   and its original instance key. The rollback also saves a safety copy.
3. Start the service and verify health, expected data and a sealed setting.
   Keep the safety copies until the recovery has been confirmed.

## Phase 3 integration

- Deserialize the optional `BackupSettings` in operator settings. Validate that
  the backup and public-snapshot buckets differ and pass the snapshot bucket
  to `BackupJob::new` and `S3Storage::new` whenever snapshots use S3.
- Acquire `lock_database` before `Store::open` in the server and every CLI
  command that opens the database. Retain the guard until database users and
  the scheduler finish. The restore command calls `restore` directly with the
  latest embedded migration version and does not open a `Store` first.
- Load `Key` from the configured key file. Call `BackupJob::run_scheduled` with
  the live store, the key and a shutdown receiver. Report `BackupJob::report`
  through operator health. Exercise both `RestoreSource` variants and surface
  `RestoreReport::safety_copy` and `RestoreReport::directory_synced` on restore.
