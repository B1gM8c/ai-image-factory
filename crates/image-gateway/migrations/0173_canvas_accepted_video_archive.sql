-- The Canvas CLI returns a resource and a download digest, never a remote URL.
-- Preserve the unknown executor outcome. Only an exact, reviewed late original
-- can publish once, settle its frozen quote and release its own held allocation.
ALTER TABLE dreamina_operator_video_success_resolutions
    ALTER COLUMN video_url DROP NOT NULL,
    ALTER COLUMN video_url_sha256 DROP NOT NULL,
    ADD CONSTRAINT dreamina_video_success_url_source CHECK (
        (evidence_mode = 'canvas_accepted_archive_v1' AND video_url IS NULL
            AND video_url_sha256 IS NULL AND expires_at_ms IS NULL)
        OR (evidence_mode <> 'canvas_accepted_archive_v1' AND video_url IS NOT NULL
            AND video_url_sha256 IS NOT NULL)),
    DROP CONSTRAINT dreamina_video_success_evidence_mode,
    ADD CONSTRAINT dreamina_video_success_evidence_mode CHECK (
        (evidence_mode = 'legacy_poll_v1' AND archive_artifact_id IS NULL
         AND archive_sha256 IS NULL AND archive_byte_size IS NULL
         AND provider_command_sha256 IS NULL)
        OR
        (evidence_mode IN ('normal_submit_archive_v1', 'canvas_accepted_archive_v1')
         AND archive_artifact_id IS NOT NULL
         AND archive_sha256 IS NOT NULL AND archive_sha256 ~ '^[a-f0-9]{64}$'
         AND archive_byte_size IS NOT NULL AND archive_byte_size > 0
         AND provider_command_sha256 IS NOT NULL AND provider_command_sha256 ~ '^[a-f0-9]{64}$')
    );

CREATE FUNCTION assert_canvas_accepted_video_archive(
    r dreamina_operator_video_success_resolutions
) RETURNS VOID LANGUAGE plpgsql AS $$
BEGIN
    IF r.evidence_mode <> 'canvas_accepted_archive_v1' OR NOT EXISTS (
        SELECT 1 FROM jobs j
        JOIN job_payloads p USING (job_id)
        JOIN provider_submissions s USING (job_id)
        JOIN executor_executions e USING (submission_id, executor_execution_id)
        JOIN provider_remote_submit_intents i USING (submission_id, executor_execution_id)
        JOIN provider_submit_recoveries recovery USING (submission_id, executor_execution_id)
        JOIN provider_remote_tasks t USING (submission_id, executor_execution_id)
        JOIN provider_remote_task_quarantines q USING (submission_id, executor_execution_id)
        JOIN executor_resolution_decisions d USING (submission_id, executor_execution_id)
        JOIN executor_terminal_reductions reduction USING (submission_id, executor_execution_id)
        JOIN executor_capacity_allocations a USING (submission_id, executor_execution_id)
        JOIN provider_receipts receipt ON receipt.receipt_id = reduction.provider_receipt_id
        JOIN work_items w ON w.work_item_id = s.work_item_id AND w.job_id = j.job_id
        JOIN job_attempts attempt ON attempt.work_item_id = w.work_item_id
            AND attempt.execution_id = w.execution_id AND attempt.lease_epoch = w.lease_epoch
            AND attempt.execution_id = s.created_by_execution_id AND attempt.lease_epoch = s.created_by_lease_epoch
        JOIN job_outputs o ON o.output_id = s.output_id AND o.job_id = j.job_id
        JOIN quota_reservations quota ON quota.reservation_id = j.reservation_id
            AND quota.job_id = j.job_id AND quota.tenant_id = j.tenant_id
        JOIN customer_billing_holds h ON h.hold_id = r.hold_id AND h.job_id = j.job_id AND h.tenant_id = j.tenant_id
        JOIN customer_price_quotes quote ON quote.quote_id = h.quote_id
            AND quote.job_id = j.job_id AND quote.tenant_id = j.tenant_id AND quote.currency = h.currency
        WHERE j.job_id = r.job_id AND s.submission_id = r.submission_id
          AND e.executor_execution_id = r.executor_execution_id
          AND o.output_id = r.output_id AND receipt.receipt_id = r.original_receipt_id
          AND j.provider_id = 'dreamina-canvas' AND s.provider_id = j.provider_id
          AND s.operation_id = 'videos.generations' AND s.completion_mode = 'remote_task'
          AND s.adapter_revision = 'dreamina-canvas.remote-task.v1' AND s.operation_binding_version = 2
          AND j.operation = 'video_generation' AND j.output_count = 1 AND j.economics_contract_version = 4
          AND j.model IN ('seedance2.6','seedance2.6flash','seedance2.5flash')
          AND j.requested_units BETWEEN 4 AND 15 AND j.billable_units = j.requested_units
          AND p.command_schema = 'dreamina-cli.submit.v1' AND p.command_schema = s.command_schema
          AND p.command_json ->> 'operation' = 'multimodal2video'
          AND p.command_json -> 'schema_version' = '1'::JSONB
          AND p.command_json -> 'duration' = to_jsonb(j.requested_units)
          AND p.command_json ->> 'model_version' = j.model
          AND p.command_json ->> 'video_resolution' IN ('480p','720p','1080p','4k')
          AND p.command_json ->> 'ratio' IN ('16:9','9:16')
          AND jsonb_array_length(p.command_json -> 'images') > 0
          AND p.command_json -> 'videos' = '[]'::JSONB AND p.command_json -> 'audios' = '[]'::JSONB
          AND s.command_hash = r.command_hash AND w.kind = 'video_single'
          AND w.lease_owner IS NULL AND w.lease_expires_at_ms IS NULL
          AND o.output_index = 0 AND o.billable_units = j.requested_units AND quota.requested_units = j.requested_units
          AND s.state = 'uncertain' AND e.state = 'uncertain'
          AND s.error_code = 'provider_remote_task_deadline' AND e.error_code = s.error_code
          AND s.result_manifest_id IS NULL AND s.remote_result_id IS NULL
          AND e.executor_owner IS NULL AND e.lease_expires_at_ms IS NULL
          AND i.provider_id = s.provider_id AND i.provider_account_id = s.provider_account_id
          AND i.state = 'attached' AND i.remote_operation_id = r.remote_operation_id
          AND i.provider_command_sha256 = r.provider_command_sha256
          AND i.execution_binding_sha256 = r.execution_binding_sha256
          AND recovery.state = 'closed' AND recovery.recovery_owner IS NULL
          AND recovery.recovery_lease_expires_at_ms IS NULL AND recovery.provider_account_id = s.provider_account_id
          AND t.state = 'uncertain' AND t.error_code = s.error_code AND t.effect_certainty = 'unknown_remote_effect'
          AND t.poll_owner IS NULL AND t.poll_lease_expires_at_ms IS NULL
          AND t.remote_operation_id = i.remote_operation_id AND t.remote_operation_id = q.remote_operation_id
          AND split_part(t.remote_operation_id, ':', 2) = s.submission_id::TEXT
          AND t.provider_id = s.provider_id AND t.provider_id = q.provider_id
          AND t.provider_account_id = s.provider_account_id AND t.provider_account_id = q.provider_account_id
          AND t.provider_deadline_at_ms = q.provider_deadline_at_ms AND t.terminal_at_ms = q.quarantined_at_ms
          AND t.deadline_quarantine_id = q.quarantine_id AND d.provider_remote_task_quarantine_id = q.quarantine_id
          AND d.decision_id = s.resolution_decision_id AND d.decision_id = e.resolution_decision_id
          AND d.source = 'remote_task_deadline' AND d.decided_at_ms = q.quarantined_at_ms
          AND d.resolved_state = 'uncertain' AND d.error_code = s.error_code
          AND d.result_manifest_id IS NULL AND d.remote_result_id IS NULL
          AND reduction.state = 'completed' AND reduction.resolved_state = 'uncertain'
          AND reduction.resolution_decision_id = d.decision_id AND reduction.quota_reservation_id = quota.reservation_id
          AND reduction.customer_artifact_id IS NULL AND reduction.remote_result_id IS NULL
          AND receipt.outcome = 'uncertain' AND receipt.receipt_schema = 'executor.resolution.v1'
          AND receipt.provider_id = s.provider_id AND receipt.evidence ->> 'error_code' = s.error_code
          AND receipt.evidence ->> 'resolution_decision_id' = d.decision_id::TEXT
          AND r.created_at_ms >= receipt.created_at_ms
          AND a.release_reconciliation_id IS NULL
          AND ((a.state = 'held' AND a.release_reason IS NULL AND a.release_decision_id IS NULL)
            OR (a.state = 'released' AND a.release_reason = 'operator_accepted_terminal'
                AND a.released_state = 'uncertain' AND a.release_decision_id = d.decision_id))
          AND quote.quote_hash = r.quote_hash AND quote.provider_id = j.provider_id
          AND quote.operation = j.operation AND quote.media_kind = 'video' AND quote.execution_surface = 'provider_cli'
          AND quote.provider_model_id = j.model AND h.held_micros = quote.max_total_micros
          AND quote.request_dimensions_json = jsonb_build_object(
              'duration', j.requested_units::TEXT, 'resolution', p.command_json ->> 'video_resolution',
              'ratio', p.command_json ->> 'ratio', 'processing_mode', 'synchronous', 'workflow', 'multimodal2video',
              'input_image_count', jsonb_array_length(p.command_json -> 'images')::TEXT,
              'input_video_count','0', 'input_audio_count','0')
          AND EXISTS (SELECT 1 FROM customer_price_quote_lines line WHERE line.job_id=j.job_id
              AND line.terminal_outcome='succeeded' AND line.metric='video_requested_second' AND line.unit='second'
              AND line.max_quantity=j.requested_units AND line.quantity_source='request_derived'
              AND line.required_confidence='exact')
    ) OR (SELECT COUNT(*) FROM provider_submissions WHERE job_id=r.job_id) <> 1
      OR (SELECT COUNT(*) FROM provider_receipts WHERE job_id=r.job_id) <> 1
      OR (SELECT COUNT(*) FROM work_items WHERE job_id=r.job_id) <> 1
      OR (SELECT COUNT(*) FROM job_attempts JOIN work_items USING(work_item_id) WHERE job_id=r.job_id) <> 1
      OR (SELECT COUNT(*) FROM customer_price_quote_lines WHERE job_id=r.job_id AND terminal_outcome='succeeded') <> 1
      OR EXISTS (SELECT 1 FROM provider_capacity_reconciliations WHERE submission_id=r.submission_id)
      OR EXISTS (SELECT 1 FROM executor_capacity_risk_waivers WHERE submission_id=r.submission_id)
      OR EXISTS (SELECT 1 FROM executor_result_manifests WHERE submission_id=r.submission_id)
      OR EXISTS (SELECT 1 FROM executor_artifact_authorities WHERE submission_id=r.submission_id)
      OR EXISTS (SELECT 1 FROM provider_remote_video_results WHERE submission_id=r.submission_id)
      OR EXISTS (SELECT 1 FROM dreamina_accepted_terminal_resolutions WHERE job_id=r.job_id)
      OR EXISTS (SELECT 1 FROM dreamina_operator_video_supplement_authorizations WHERE job_id=r.job_id)
      OR EXISTS (SELECT 1 FROM dreamina_manual_video_cancellations WHERE job_id=r.job_id)
      OR EXISTS (SELECT 1 FROM dreamina_operator_video_supplement_cancellations WHERE job_id=r.job_id)
      OR EXISTS (SELECT 1 FROM dreamina_operator_rejection_resolutions WHERE job_id=r.job_id)
    THEN
        RAISE EXCEPTION 'Canvas archive requires one exact accepted deadline quarantine and original quote';
    END IF;
END;
$$;

-- Extend only the matching archive branches. Abort on schema drift rather than
-- weakening a legacy guard or replacing an unrelated operator authority.
DO $migration$
DECLARE target REGPROCEDURE; definition TEXT; old TEXT; replacement TEXT; occurrences INTEGER;
BEGIN
    FOR target, old, replacement, occurrences IN VALUES
        ('assert_operator_dreamina_video_success_evidence(dreamina_operator_video_success_resolutions)'::REGPROCEDURE,
         $old$IF resolution.evidence_mode = 'normal_submit_archive_v1' THEN$old$,
         $new$IF resolution.evidence_mode = 'canvas_accepted_archive_v1' THEN
            PERFORM assert_canvas_accepted_video_archive(resolution);
            RETURN;
         ELSIF resolution.evidence_mode = 'normal_submit_archive_v1' THEN$new$, 1),
        ('assert_operator_dreamina_normal_video_archive_publication(dreamina_operator_video_success_resolutions)'::REGPROCEDURE,
         $old$resolution.evidence_mode <> 'normal_submit_archive_v1'$old$,
         $new$resolution.evidence_mode NOT IN ('normal_submit_archive_v1','canvas_accepted_archive_v1')$new$, 1),
        ('assert_operator_dreamina_video_success(uuid)'::REGPROCEDURE,
         $old$CASE resolution.evidence_mode WHEN 'normal_submit_archive_v1'$old$,
         $new$CASE resolution.evidence_mode WHEN 'canvas_accepted_archive_v1' THEN 'provider_remote_task_deadline' WHEN 'normal_submit_archive_v1'$new$, 2),
        ('validate_operator_dreamina_video_success_insert()'::REGPROCEDURE,
         $old$CASE NEW.evidence_mode WHEN 'normal_submit_archive_v1'$old$,
         $new$CASE NEW.evidence_mode WHEN 'canvas_accepted_archive_v1' THEN 'provider_remote_task_deadline' WHEN 'normal_submit_archive_v1'$new$, 2),
        ('assert_operator_dreamina_video_success(uuid)'::REGPROCEDURE,
         $old$CASE WHEN resolution.evidence_mode = 'normal_submit_archive_v1'$old$,
         $new$CASE WHEN resolution.evidence_mode IN ('normal_submit_archive_v1','canvas_accepted_archive_v1')$new$, 1),
        ('validate_v4_provider_usage_fact_insert()'::REGPROCEDURE,
         $old$CASE WHEN resolution.evidence_mode = 'normal_submit_archive_v1'$old$,
         $new$CASE WHEN resolution.evidence_mode IN ('normal_submit_archive_v1','canvas_accepted_archive_v1')$new$, 1),
        ('assert_operator_dreamina_video_success(uuid)'::REGPROCEDURE,
         $old$IF original_duration NOT IN (10,15) THEN$old$,
         $new$IF resolution.evidence_mode = 'canvas_accepted_archive_v1' THEN
            PERFORM assert_operator_dreamina_normal_video_archive_publication(resolution);
            IF NOT EXISTS (SELECT 1 FROM executor_capacity_allocations a
                WHERE a.submission_id = resolution.submission_id
                  AND a.executor_execution_id = resolution.executor_execution_id
                  AND a.state = 'released' AND a.release_reason = 'operator_accepted_terminal'
                  AND a.released_state = 'uncertain' AND a.release_decision_id = resolution.executor_execution_id
                  AND a.release_reconciliation_id IS NULL) THEN
                RAISE EXCEPTION 'Canvas archive has not closed the original allocation';
            END IF;
         ELSIF original_duration NOT IN (10,15) THEN$new$, 1),
        ('assert_operator_dreamina_video_success(uuid)'::REGPROCEDURE,
         $old$resolution.evidence_mode = 'normal_submit_archive_v1' AND projection.artifact_count$old$,
         $new$resolution.evidence_mode IN ('normal_submit_archive_v1','canvas_accepted_archive_v1') AND projection.artifact_count$new$, 1),
        ('assert_operator_dreamina_video_success(uuid)'::REGPROCEDURE,
         $old$fact.provider_id = 'dreamina-cli'$old$,
         $new$fact.provider_id = submission.provider_id$new$, 1),
        ('validate_v4_provider_usage_fact_insert()'::REGPROCEDURE,
         $old$resolution.evidence_mode = 'legacy_poll_v1'$old$,
         $new$resolution.evidence_mode = 'legacy_poll_v1'
                            OR (resolution.evidence_mode = 'canvas_accepted_archive_v1' AND job.provider_id = 'dreamina-canvas')$new$, 1),
        ('validate_v4_provider_usage_fact_insert()'::REGPROCEDURE,
         $old$AND resolution.output_id = NEW.output_id
                       AND NEW.provider_id = 'dreamina-cli'
                 ) THEN 'succeeded' WHEN contract_version = 4$old$,
         $new$AND resolution.output_id = NEW.output_id
                       AND NEW.provider_id = CASE resolution.evidence_mode WHEN 'canvas_accepted_archive_v1'
                           THEN 'dreamina-canvas' ELSE 'dreamina-cli' END
                 ) THEN 'succeeded' WHEN contract_version = 4$new$, 1),
        ('enforce_executor_capacity_allocation_transition()'::REGPROCEDURE,
         $old$SELECT 1 FROM dreamina_accepted_terminal_resolutions r$old$,
         $new$SELECT 1 FROM (
                    SELECT submission_id, executor_execution_id FROM dreamina_accepted_terminal_resolutions
                    UNION ALL
                    SELECT submission_id, executor_execution_id FROM dreamina_operator_video_success_resolutions
                    WHERE evidence_mode = 'canvas_accepted_archive_v1') r$new$, 1),
        ('enforce_provider_submit_deadline_capacity_hold()'::REGPROCEDURE,
         $old$SELECT 1 FROM dreamina_accepted_terminal_resolutions r$old$,
         $new$SELECT 1 FROM (
                    SELECT submission_id, executor_execution_id FROM dreamina_accepted_terminal_resolutions
                    UNION ALL
                    SELECT submission_id, executor_execution_id FROM dreamina_operator_video_success_resolutions
                    WHERE evidence_mode = 'canvas_accepted_archive_v1') r$new$, 1),
        ('enforce_provider_remote_task_quarantine_projection()'::REGPROCEDURE,
         $old$AND allocation.state = 'held'
            AND allocation.release_reason IS NULL
            AND allocation.release_decision_id IS NULL$old$,
         $new$AND ((allocation.state = 'held' AND allocation.release_reason IS NULL
                    AND allocation.release_decision_id IS NULL)
                 OR (allocation.state = 'released' AND allocation.release_reason = 'operator_accepted_terminal'
                    AND allocation.release_decision_id = decision.decision_id
                    AND allocation.released_state = 'uncertain'
                    AND EXISTS (SELECT 1 FROM dreamina_operator_video_success_resolutions r
                        WHERE r.submission_id = task.submission_id AND r.executor_execution_id = task.executor_execution_id
                          AND r.evidence_mode = 'canvas_accepted_archive_v1')))$new$, 1)
    LOOP
        definition := pg_get_functiondef(target);
        IF (length(definition) - length(replace(definition, old, ''))) / length(old) <> occurrences THEN
            RAISE EXCEPTION 'unexpected original archive guard in %: %', target, old;
        END IF;
        EXECUTE replace(definition, old, replacement);
    END LOOP;
END;
$migration$;
