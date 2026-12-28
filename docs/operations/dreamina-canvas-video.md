# Seedance video on the Canvas CLI

The video executor is opt-in. Deploying the gateway alone must leave existing
Dreamina video and Canvas image routes unchanged. Do not alias new models to
legacy Dreamina or Ark. The three public IDs must match their Factory provider
and execution model IDs.

| Factory ID | Official Canvas model | Output resolution and list credits per second |
|---|---|---|
| seedance2.6 | seedance_2.6 | 720p 26, 1080p 64, 4k 99 |
| seedance2.6flash | seedance_2.6_flash | 720p 10, 1080p 18 |
| seedance2.5flash | seedance_2.5_flash | 480p 9, 720p 19 |

The authenticated [Canvas CLI](https://jimeng.jianying.com/tutorials/canvas-cli)
catalog and [Jimeng video controls](https://jimeng.jianying.com/ai-tool/home?type=video)
were checked on 2026-12-19. Rates here define the submission ceiling. Temporary
account offers are excluded. The exact upstream charge may differ. Count the
output seconds plus the ceiling of combined input video milliseconds divided
by 1000. Keep output duration separate. One result, 4–30 whole seconds.
No reference time surcharge on legacy models.

## Bring up a separate profile

1. Use the verified release procedure in [GitHub deployment](github-release-deployment.md).
   Save current profile, route and pricing revisions. Verify that the gateway
   and remote worker use GATEWAY_IMAGES_GENERATION_CONTRACT=customer-pricing-v4.
   On Linux amd64 install the official CLI 1.6.0 side by side with the image
   CLI. Verify its publisher checksum, then verify this executable pin.

   ```sh
   file=/opt/ai-image-factory/providers/dreamina-canvas/1.6.0/bin/dreamina-canvas
   sha=f2e73c9737523dabf209c84b3c6ba86ea7774daba49101551865f471d0110a83
   printf '%s  %s\n' "$sha" "$file" | sha256sum -c -
   ```

2. Start from [the remote profile example](../../deploy/systemd/dreamina-canvas-remote.env.example).
   Use a new profile key for EXECUTOR_PROFILE_KEY, PROVIDER_SUBMITTER_PROFILE_KEY
   and PROVIDER_POLLER_PROFILE_KEY, its own submit/poll directories, journal,
   state directory and private project. Set both EXECUTABLE fields and both
   EXECUTABLE_SHA256 fields to the video values above. Use
   PROVIDER_POLLER_MAX_ARTIFACT_BYTES=268435456 and
   PROVIDER_POLLER_MAX_MATERIALIZATIONS=1. Keep WORKER_MAX_IN_FLIGHT=1
   for the handoff worker.
   Use the installed release's remote-submit-runner digest.
3. Use the service account's existing managed Canvas HOME, keyring, OAuth
   profile, credential pool, revision and verified account fingerprint when
   sharing the same account. Do not start a second keyring against that HOME.
   Verify auth account and model ls --type video --refresh as the service
   identity. Never import an operator's temporary device session. With the
   operator database environment and EXECUTOR_CREDENTIAL_POOL_KEY,
   EXECUTOR_PROVIDER_ACCOUNT_KEY, EXECUTOR_CREDENTIAL_REF,
   EXECUTOR_CREDENTIAL_REVISION, EXECUTOR_CANVAS_CREDENTIAL_HOME,
   EXECUTOR_CANVAS_ACCOUNT_FINGERPRINT_SHA256, EXECUTOR_PROFILE_KEY and
   EXECUTOR_MAX_CONCURRENCY=1 set for the shared account's base policy, run
   `/opt/ai-image-factory/current/bin/factoryctl provision-dreamina-canvas-video-profile`.
   Bind the returned account and credential pool to the new environment only.
4. Activate the three instances for the new profile and check their logs
   and runtime registrations before publishing the route.

   ```sh
   for daemon in provider-submitd provider-pollerd remote-workerd; do
     unit=$(systemd-escape --template="ai-image-factory-$daemon@.service" "$EXECUTOR_PROFILE_KEY") || exit 1
     systemctl start "$unit"
     systemctl is-active "$unit"
   done
   ```

5. Publish a new dreamina-canvas / videos.generations route, the three exact
   mappings and customer V4 per-second rates for each resolution. Include
   text2video, image2video, frames2video and multimodal2video. Bind the new
   route to the existing Blog project key without replacing its other bindings.
   Verify GET /v1/models through that key. Expect owned_by=dreamina-canvas
   and a dreamina-cli-videos-v1 surface with provider_id=dreamina-cli.
   Enable Blog retail rules only after verifying all mappings and previews.
   For a no-spend check use node create video --dry-run with no --run,
   and local fixture tests. Never submit a production generation as a probe.

Once Canvas accepts a video, Factory polls that original operation for up to
24 hours from acceptance. The submit timeout still controls how long Factory
can obtain the acceptance receipt. Apply migration 0171 with the standard
[worker drain and shutdown](production-release.md), and verify that no Canvas
video poll lease is still recorded. The migration extends eligible tasks that
are still waiting and within 24 hours of acceptance.

## Enable video concurrency for one profile

After migration 0172 and rollout of the matching binaries, use the operator
database session with the production schema selected. Read back the exact
profile, account and policy revision before enabling concurrency.

```sql
\set ON_ERROR_STOP on
SELECT execution_profile_id AS video_profile_id, provider_account_id AS account_id,
       resource_policy_id AS policy_id, resource_policy_revision AS policy_revision
FROM provider_execution_profiles
WHERE profile_key = 'seedance26-primary'
  AND provider_id = 'dreamina-canvas' AND operation_id = 'videos.generations'
\gset

SELECT configure_canvas_video_concurrency(
    :'video_profile_id'::uuid, :'account_id'::uuid, :'policy_id'::uuid,
    :'policy_revision'::bigint, 0, 20, 'approved change reference');

SELECT control_version, desired_max_concurrency, requested_by, operator_reference,
       executor_profile_allocated_count(
           execution_profile_id, resource_policy_id, resource_policy_revision) AS video_in_flight
FROM canvas_video_concurrency
WHERE execution_profile_id = :'video_profile_id'::uuid;
```

The first query must return exactly one profile. An existing held video counts
toward the new limit. Canvas image uses its existing base slot.
The first change sets 20. Later changes require the read-back control version
and accept values from 1 to 30. A lower setting blocks new provider allocations
until existing jobs drain below the limit. Apply changes to the submitter and
poller lane counts by restarting those two instances for the selected video
profile through the normal drain procedure. Verify their readiness and retain
the one-download limit unless a separate load test justifies changing it. Video
status and temporary read retries are spaced by 5–10 seconds per original submission.
The provider can still queue accepted operations according to its own scheduling.

Use the SQL readback above for the selected profile's limit and occupancy.
The account scheduling screen edits the account's base limit.

## Rollback

To reduce video concurrency, set the selected profile back to 1 using its
current control version, wait for the excess work to drain and restart its
submitter and poller. Keep binaries compatible with the installed schema.

Disable just the three Blog entries, then stop new dispatch to the new route.
Keep polling existing submissions by their original IDs through settlement.
After drain, retire the new binding and profile, preserving the prior routes,
artifacts, journal and shared keyring. Revert the release with the normal
verified updater if necessary. Never recreate an uncertain job to test recovery.
