use std::sync::Arc;

use anyhow::Result;
use omni_tunnel_app::{ConnectionTarget, Reporter};

pub async fn run(
    target: &ConnectionTarget,
    user: String,
    reporter: Arc<dyn Reporter>,
) -> Result<u8> {
    omni_tunnel_app::operations::idle(target, &user, reporter).await
}
