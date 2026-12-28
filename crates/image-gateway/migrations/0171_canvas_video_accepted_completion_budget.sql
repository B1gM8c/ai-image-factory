-- Canvas video uses the finite completion budget after an original acceptance.
-- The frozen submit deadline and the legacy CLI's tracking authority stay separate.
-- Poll transactions lock the task before reading the completion budget.
LOCK TABLE provider_remote_tasks IN SHARE ROW EXCLUSIVE MODE;

ALTER TABLE accepted_completion_budgets
    DROP CONSTRAINT accepted_completion_budgets_grant_source_check,
    ADD CONSTRAINT accepted_completion_budgets_grant_source_check CHECK (
        grant_source IN ('accepted_attach', 'migration_0143', 'migration_0147', 'migration_0171'));

DO $migration$
DECLARE definition TEXT; patched TEXT;
BEGIN
    definition := pg_get_functiondef('dreamina_accepted_completion_budget_eligible(uuid)'::REGPROCEDURE);
    patched := replace(definition, $old$task.provider_id = 'dreamina-cli'$old$,
        'task.provider_id = submission.provider_id');
    IF patched = definition THEN RAISE EXCEPTION 'completion budget task provider guard drift'; END IF;
    definition := patched;
    patched := replace(definition, $old$submission.provider_id = 'dreamina-cli'$old$, $new$(
                  submission.provider_id = 'dreamina-cli'
                  OR (
                      submission.provider_id = 'dreamina-canvas'
                      AND submission.operation_id = 'videos.generations'
                      AND submission.adapter_revision = 'dreamina-canvas.remote-task.v1'
                      AND submission.command_schema = 'dreamina-cli.submit.v1'
                      AND submission.operation_binding_version = 2
                      AND submission.completion_mode = 'remote_task'
                      AND job.provider_id = task.provider_id
                      AND submission.provider_account_id = task.provider_account_id
                      AND intent.provider_id = task.provider_id
                      AND intent.provider_account_id = task.provider_account_id
                      AND recovery.provider_id = task.provider_id
                      AND recovery.provider_account_id = task.provider_account_id
                  )
              )$new$);
    IF patched = definition THEN RAISE EXCEPTION 'completion budget submission provider guard drift'; END IF;
    EXECUTE patched;

    definition := pg_get_functiondef('validate_accepted_completion_budget()'::REGPROCEDURE);
    patched := replace(definition, $old$task.provider_id <> 'dreamina-cli'$old$, $new$
          task.provider_id NOT IN ('dreamina-cli', 'dreamina-canvas')
       OR (NEW.grant_source = 'migration_0171' AND task.provider_id <> 'dreamina-canvas')
       OR (task.provider_id = 'dreamina-canvas'
           AND NEW.grant_source NOT IN ('accepted_attach', 'migration_0171'))$new$);
    IF patched = definition THEN RAISE EXCEPTION 'completion budget insert provider guard drift'; END IF;
    EXECUTE patched;

    definition := pg_get_functiondef('grant_dreamina_accepted_completion_budget()'::REGPROCEDURE);
    patched := replace(definition, $old$NEW.provider_id <> 'dreamina-cli'$old$, $new$
          (NEW.provider_id <> 'dreamina-cli' AND NOT (
               NEW.provider_id = 'dreamina-canvas' AND NEW.operation_id = 'videos.generations'))$new$);
    IF patched = definition THEN RAISE EXCEPTION 'completion budget attach provider guard drift'; END IF;
    EXECUTE patched;

    definition := pg_get_functiondef('dreamina_accepted_tracking_eligible(uuid)'::REGPROCEDURE);
    patched := replace(definition, 'WHERE task.submission_id = target', $new$
        WHERE task.submission_id = target AND task.provider_id = 'dreamina-cli'$new$);
    IF patched = definition THEN RAISE EXCEPTION 'accepted tracking provider guard drift'; END IF;
    EXECUTE patched;
END;
$migration$;

-- A drained upgrade can extend still-waiting originals within their 24h
-- window. It never reopens a quarantine or changes a persisted poll lease.
DO $migration$
DECLARE candidate_row provider_remote_tasks%ROWTYPE;
BEGIN
    IF EXISTS (
        SELECT 1 FROM provider_remote_tasks task
        JOIN provider_submissions submission USING (submission_id, executor_execution_id)
        WHERE task.provider_id = 'dreamina-canvas' AND submission.operation_id = 'videos.generations'
          AND task.state = 'provider_waiting' AND task.poll_owner IS NOT NULL
    ) THEN
        RAISE EXCEPTION 'Canvas video completion budget migration requires drained poll leases';
    END IF;

    FOR candidate_row IN
        SELECT candidate.* FROM provider_remote_tasks candidate
        JOIN provider_submissions submission USING (submission_id, executor_execution_id)
        WHERE candidate.provider_id = 'dreamina-canvas' AND submission.operation_id = 'videos.generations'
          AND candidate.state = 'provider_waiting'
          AND candidate.created_at_ms <= 9223372036768375807
          AND candidate.created_at_ms + 86400000 > candidate.provider_deadline_at_ms
          AND candidate.created_at_ms + 86400000 > floor(extract(epoch FROM clock_timestamp()) * 1000)::BIGINT
          AND NOT EXISTS (SELECT 1 FROM accepted_completion_budgets WHERE submission_id = candidate.submission_id)
          AND dreamina_accepted_completion_budget_eligible(candidate.submission_id)
        FOR UPDATE OF candidate
    LOOP
        INSERT INTO accepted_completion_budgets
          (submission_id, executor_execution_id, remote_operation_id, original_submit_deadline_at_ms,
           accepted_at_ms, completion_deadline_at_ms, policy_version, grant_source, granted_at_ms)
        VALUES (candidate_row.submission_id, candidate_row.executor_execution_id,
                candidate_row.remote_operation_id, candidate_row.provider_deadline_at_ms,
                candidate_row.created_at_ms, candidate_row.created_at_ms + 86400000, 1, 'migration_0171',
                floor(extract(epoch FROM clock_timestamp()) * 1000)::BIGINT);
    END LOOP;
END;
$migration$;
