//! Shared leaf context helpers for MCP tool handlers.

use anyhow::Result;

use crate::{cli, graph::GraphClient};

pub(super) async fn map_graph_err<T>(graph: &GraphClient, res: Result<T>) -> Result<T, String> {
    match res {
        Ok(val) => Ok(val),
        Err(err) => Err(format!(
            "{:#}",
            cli::wrap_graph_permission_error(graph, err).await
        )),
    }
}
