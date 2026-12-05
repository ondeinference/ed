//! The native half of the `edagents` Python package. The public API is the Python module in
//! `python/edagents`; this crate only carries it across to `ed-acp` and `ed-a2a`.

mod a2a;
mod agent;
mod profile;
mod toolset;
mod types;

use std::future::Future;
use std::sync::OnceLock;
use std::time::Duration;

use pyo3::create_exception;
use pyo3::exceptions::PyException;
use pyo3::prelude::*;
use tokio::runtime::Runtime;

create_exception!(_ed, AgentError, PyException, "The agent could not do it.");

fn runtime() -> PyResult<&'static Runtime> {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    if let Some(runtime) = RUNTIME.get() {
        return Ok(runtime);
    }
    let built = Runtime::new().map_err(|e| AgentError::new_err(e.to_string()))?;
    Ok(RUNTIME.get_or_init(|| built))
}

/// Block on `future` with the GIL released, still answering Ctrl-C.
fn wait<T: Send>(py: Python<'_>, future: impl Future<Output = T> + Send) -> PyResult<T> {
    let runtime = runtime()?;
    py.detach(|| {
        runtime.block_on(async {
            tokio::pin!(future);
            loop {
                tokio::select! {
                    out = &mut future => return Ok(out),
                    () = tokio::time::sleep(Duration::from_millis(100)) => {
                        Python::attach(|py| py.check_signals())?;
                    }
                }
            }
        })
    })
}

#[pymodule]
fn _ed(py: Python<'_>, module: &Bound<'_, PyModule>) -> PyResult<()> {
    // Quiet unless `RUST_LOG` asks. Another subscriber in the process wins.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .try_init();
    module.add("AgentError", py.get_type::<AgentError>())?;
    module.add_class::<agent::NativeAgent>()?;
    module.add_class::<a2a::ServerHandle>()?;
    module.add_function(wrap_pyfunction!(a2a::serve, module)?)?;
    module.add_function(wrap_pyfunction!(a2a::send, module)?)?;
    Ok(())
}
