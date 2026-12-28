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
   PROVIDER_POLLER_MAX_ARTIFACT_BYTES=268435456. Keep MAX_IN_FLIGHT=1.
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
   EXECUTOR_MAX_CONCURRENCY=1 set, run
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

## Rollback

Disable just the three Blog entries, then stop new dispatch to the new route.
Keep polling existing submissions by their original IDs through settlement.
After drain, retire the new binding and profile, preserving the prior routes,
artifacts, journal and shared keyring. Revert the release with the normal
verified updater if necessary. Never recreate an uncertain job to test recovery.
