//! Synthetic transport for the offline UI harness and queue tests only.
//! The desktop executable always goes through the bundled app-server.
use super::{Job, Turn, TurnError, Value};
use thousandponds_core::{MAX_ROUNDS, Step};

pub(super) fn drive(
    job: &Job<'_>,
    mut reply: impl FnMut(&[Value]) -> Result<Turn, TurnError>,
) -> Result<Option<String>, TurnError> {
    for _ in 0..=MAX_ROUNDS {
        let input = job.input()?;
        let turn = reply(&input)?;
        job.check()?;
        match turn {
            Turn::Transient { .. } => return Err(TurnError::Failed("测试数据不支持此操作".into())),
            Turn::Final(text) => return Ok(Some(text)),
            Turn::Call {
                output,
                call_id,
                action,
            } => {
                if job.apply(&output, &call_id, action)? == Step::Waiting {
                    return Ok(None);
                }
            }
        }
    }
    Err(TurnError::Failed("任务已达到工具调用次数上限".into()))
}
