use super::super::{
    accepted_completion_budget::{advance_clock, controlled_clock, immutable_submit_fingerprint},
    canvas_video_completion_budget::accepted_canvas_video,
};
use super::*;
use gpt_image_2_gateway::{
    DreaminaVideoArchiveResolutionRequest, provider_tasks::ProviderTaskDeadlineStore,
    resolve_dreamina_video_archive,
};

#[tokio::test]
async fn canvas_archive_settles_only_the_original_accepted_video_once() -> TestResult {
    let Some(mut db) = TestDatabase::new_through(1000, 170).await? else {
        return Ok(());
    };
    let result = async {
        controlled_clock(&mut db).await?;
        let pool = &db.pool;
        let (video,scope) = accepted_canvas_video(pool).await?;
        advance_clock(pool, 601_000).await?;
        let tasks = PostgresProviderTaskStore::new(pool.clone());
        tasks.resolve_due_remote_task_deadline(&scope).await.map_err(debug_error)?
            .ok_or("expected pre-upgrade quarantine")?;
        let terminal = PostgresExecutorTerminalStore::new(pool.clone());
        let lease = terminal.claim_terminal("offline-archive",60_000).await.map_err(debug_error)?
            .ok_or("expected original reduction")?;
        terminal.complete_terminal(&lease,None).await.map_err(debug_error)?;
        let original = immutable_submit_fingerprint(pool,video.submission_id).await?;
        sqlx::migrate!("./migrations").run(pool).await.map_err(debug_error)?;
        let (mut review,command):(serde_json::Value,serde_json::Value)=sqlx::query_as(r#"
            SELECT jsonb_build_object(
    'schema_version',1,'evidence_mode','canvas_accepted_archive_v1','job_id',j.job_id,
    'submission_id',s.submission_id,'executor_execution_id',s.executor_execution_id,
    'tenant_id',j.tenant_id,'provider_account_id',s.provider_account_id,
    'account_home_sha256',encode(sha256(convert_to(env.environment_ref,'UTF8')),'hex'),
    'quote_hash',quote.quote_hash,'source_command_sha256',s.command_hash,
    'provider_command_sha256',i.provider_command_sha256,
    'execution_binding_sha256',i.execution_binding_sha256,'remote_operation_id',i.remote_operation_id),
    p.command_json
    FROM jobs j JOIN provider_submissions s USING(job_id)
    JOIN provider_remote_submit_intents i USING(submission_id,executor_execution_id)
    JOIN job_payloads p ON p.job_id=j.job_id
    JOIN customer_price_quotes quote ON quote.job_id=j.job_id
    JOIN provider_account_environments env ON env.provider_account_id=s.provider_account_id
       AND env.provider_id='dreamina-canvas' AND env.environment_kind='dreamina_canvas_home_v1' AND env.state='active'
    WHERE j.job_id=$1
        "#).bind(video.job_id).fetch_one(pool).await.map_err(debug_error)?;
        let directory=tempfile::tempdir().map_err(debug_error)?;
        let root=fs::canonicalize(directory.path()).map_err(debug_error)?;
        fs::set_permissions(&root,fs::Permissions::from_mode(0o700)).map_err(debug_error)?;
        let resource=Uuid::new_v4();
        let project=video.remote_operation_id.split_once(':').unwrap().0;
        let operation=json!({"schemaVersion":"2","ok":true,"data":{
            "operationRef":video.submission_id,"state":"succeeded","submissionOutcome":"accepted",
            "submission":{"state":"completed","resubmittable":false},
            "resources":[{"resourceId":resource,"sourceProjectId":project,"state":"succeeded"}]}});
        let mp4_bytes=mp4(1920,1080,5057);
        let tenant=review["tenant_id"].as_str().unwrap().to_string();
        review["operator_reference"]=json!("offline:archive");
        let mut request=DreaminaVideoArchiveResolutionRequest{
            job_id:video.job_id,submission_id:video.submission_id,
            executor_execution_id:lease.executor_execution_id,
            reviewed_recovery_sha256:String::new(),operator_reference:"offline:archive".to_string(),
        };
        let blobs=Arc::new(InMemoryArtifactBlobStore::default());
        for case in ["project","submission","resource","replayable","mime","shape","digest","binding","quote","valid"] {
            let mut proof=review.clone();
            let mut status=operation.clone();
            let other=mp4(1080,1920,5000);
            let bytes=if case=="shape"{&other}else{&mp4_bytes};
            let mut download=json!({"schemaVersion":"2","ok":true,"data":{"path":root.join("result.mp4"),
                "size":bytes.len(),"resourceId":resource,"sha256":sha256(bytes)}});
            match case {
                "project"=>status["data"]["resources"][0]["sourceProjectId"]=json!(Uuid::new_v4()),
                "submission"=>status["data"]["operationRef"]=json!(Uuid::new_v4()),
                "resource"=>download["data"]["resourceId"]=json!(Uuid::new_v4()),
                "replayable"=>status["data"]["submission"]["resubmittable"]=json!(true),
                "mime"=>download["data"]["contentType"]=json!("image/png"),
                "digest"=>download["data"]["sha256"]=json!("f".repeat(64)),
                "binding"=>proof["execution_binding_sha256"]=json!("b".repeat(64)),
                "quote"=>proof["quote_hash"]=json!("d".repeat(64)),
                _=>{}
            }
            for (name,data) in [
                ("operation.json",serde_json::to_vec(&status).unwrap()),
                ("download.json",serde_json::to_vec(&download).unwrap()),
                ("command.bin",serde_json::to_vec(&command).unwrap()),
                ("result.mp4",bytes.clone()),
            ]{
                write(&root,name,&data)?;
                proof["files"][name]=json!(sha256(&data));
            }
            let data=serde_json::to_vec(&proof).unwrap();
            write(&root,"review.json",&data)?;
            request.reviewed_recovery_sha256=sha256(&data);
            if case=="valid"{break;}
            require(resolve_dreamina_video_archive(pool,&*blobs,&root,&request).await.is_err(),format!("accepted wrong {case}"))?;
        }
        let before:(String,String,i64)=sqlx::query_as("SELECT a.state,h.state,(SELECT count(*) FROM artifacts WHERE job_id=h.job_id) FROM executor_capacity_allocations a JOIN provider_submissions s USING(submission_id) JOIN customer_billing_holds h ON h.job_id=s.job_id WHERE s.job_id=$1").bind(video.job_id).fetch_one(pool).await.map_err(debug_error)?;
        require(before==("held".into(),"held".into(),0),"invalid archive changed capacity or money")?;
        let (a,b)=tokio::join!(resolve_dreamina_video_archive(pool,&*blobs,&root,&request),resolve_dreamina_video_archive(pool,&*blobs,&root,&request));
        let a=a.map_err(debug_error)?;
        require(a==b.map_err(debug_error)? && a.archive_sha256==sha256(&mp4_bytes) && a.settlement.committed_units==5 && a.settlement.captured_micros==15,
           "replay, bytes or original pricing changed")?;
        let store=PostgresExecutionSettlementStore::new(pool.clone(),blobs);
        let status=store.video_status(&tenant,request.job_id).await.map_err(debug_error)?;
        require(matches!(status, Some(gpt_image_2_gateway::settlement::VideoResultStatus::Succeeded{artifact_id,..}) if artifact_id==a.artifact_id),"missing original video in status")?;
        let artifact=store.load_video_artifact(&tenant,a.artifact_id).await.map_err(debug_error)?.ok_or("missing original bytes")?;
        require(artifact.bytes==mp4_bytes && artifact.media_type=="video/mp4","wrong MP4 delivered")?;
        let after:(String,String,i64,i64,i64,i64)=sqlx::query_as(
        "SELECT a.state,t.state,(SELECT count(*) FROM provider_submissions WHERE job_id=$1),
           (SELECT count(*) FROM ledger_transactions WHERE source_job_id=$1),
           (SELECT count(*) FROM provider_usage_facts WHERE job_id=$1 AND provider_id='dreamina-canvas'),
           (SELECT count(*) FROM provider_remote_task_quarantines WHERE submission_id=$2)
           FROM executor_capacity_allocations a JOIN provider_remote_tasks t USING(submission_id)
           WHERE a.submission_id=$2").bind(video.job_id).bind(video.submission_id).fetch_one(pool).await.map_err(debug_error)?;
        require(after==("released".into(),"uncertain".into(),1,1,1,1),format!("unexpected archive state {after:?}"))?;
        require(original==immutable_submit_fingerprint(pool,video.submission_id).await?,"archive changed original acceptance")
    }.await;
    result.and(db.cleanup().await)
}
