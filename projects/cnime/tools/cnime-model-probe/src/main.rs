#![forbid(unsafe_code)]

use std::env;
use std::error::Error;
use std::path::PathBuf;
use std::time::Duration;

use ime_model_api::{
    MAX_RANK_DEADLINE_MS, PoolIdentity, RankCandidate, RankDecision, RankRequest,
    WholeCandidatePool, decide_rank_response,
};
use ime_model_ort::{ModelIdentity, ModelPackagePaths, OrtRanker};
use ime_types::{CandidateId, ContextEpoch, ContextId, Generation};
use serde_json::json;

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let arguments = env::args_os().skip(1).collect::<Vec<_>>();
    if arguments.len() != 5 {
        return Err(
            "usage: cnime-model-probe <runtime> <model> <config> <vocab> <left-context>".into(),
        );
    }
    let paths = ModelPackagePaths {
        runtime: PathBuf::from(&arguments[0]),
        model: PathBuf::from(&arguments[1]),
        config: PathBuf::from(&arguments[2]),
        vocab: PathBuf::from(&arguments[3]),
    };
    let left_context = arguments[4]
        .to_str()
        .ok_or("left context must be valid UTF-8")?;
    let pool = WholeCandidatePool::new(
        PoolIdentity {
            context_id: ContextId(1),
            context_epoch: ContextEpoch(2),
            generation: Generation(3),
            pool_revision: 4,
        },
        "xian jin",
        7,
        2,
        vec![
            RankCandidate::new(CandidateId(1), "现金", 300.0, 0, 7)?,
            RankCandidate::new(CandidateId(2), "先进", 200.0, 1, 7)?,
            RankCandidate::new(CandidateId(3), "现今", 100.0, 2, 7)?,
            RankCandidate::new(CandidateId(4), "陷进", 50.0, 3, 7)?,
            RankCandidate::new(CandidateId(5), "献金", 25.0, 4, 7)?,
        ],
    )?;
    let request = RankRequest::from_pool(5, &pool, left_context, MAX_RANK_DEADLINE_MS)?;
    let mut ranker = OrtRanker::load(
        &paths,
        ModelIdentity {
            model_id: "cnime/transformer-fixture".to_owned(),
            model_version: "0.1.1".to_owned(),
        },
        2,
    )?;
    let response = ranker.rank(&request)?;
    let decision = decide_rank_response(
        &request,
        &response,
        Duration::from_micros(response.inference_us()),
        false,
    );
    let selected_id = match decision {
        RankDecision::Apply(id) => id.0,
        RankDecision::Reject(reason) => {
            return Err(format!("response rejected: {reason:?}").into());
        }
    };
    let selected_text = request
        .candidates()
        .iter()
        .find(|candidate| candidate.stable_id().0 == selected_id)
        .map(|candidate| candidate.text())
        .ok_or("selected ID is outside the request")?;
    let scores = response
        .scores()
        .iter()
        .map(|score| {
            let text = request
                .candidates()
                .iter()
                .find(|candidate| candidate.stable_id() == score.stable_id)
                .map(|candidate| candidate.text())
                .unwrap_or("");
            json!({
                "stable_id": score.stable_id.0,
                "text": text,
                "score": score.score,
            })
        })
        .collect::<Vec<_>>();
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "selected_id": selected_id,
            "selected_text": selected_text,
            "inference_us": response.inference_us(),
            "scores": scores,
        }))?
    );
    Ok(())
}
