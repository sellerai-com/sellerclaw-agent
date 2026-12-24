//! The real parts put together.

use std::sync::Arc;

use crate::cloud_http::HttpCloud;
use crate::computer::Computer;
use crate::config::Config;
use crate::container::ContainerAgent;
use crate::engine::docker::{self, Docker};
use crate::engine::{self, Engine};
use crate::flow::{Parts, Site};
use crate::host::{Host, RealHost};
use crate::saved::Store;

pub fn parts(config: Config, version: &str) -> Parts {
    let host: Arc<dyn Host> = Arc::new(RealHost);
    let site = |engine: Arc<dyn Engine>| Site {
        agent: Arc::new(ContainerAgent::new(&config, engine.clone())),
        engine,
    };
    Parts {
        version: version.into(),
        store: Store::new(&config.home),
        cloud: Arc::new(HttpCloud::new(&config, version)),
        system: Arc::new(Computer::new(&config, host.clone())),
        own: site(engine::own(&config, host.clone())),
        docker: site(Arc::new(Docker::new(&config, host))),
        by_command: dirs::home_dir().and_then(|home| docker::by_command(&home)),
        config,
    }
}
