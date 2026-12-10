use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);
pub struct OwnerFixture {
    pub root: PathBuf,
}
impl OwnerFixture {
    pub fn new(package: &str, kind: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "boundary-test-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(root.join("scripts")).unwrap();
        // Fixture only: production approval, locks and hashes are validated by the real owner.
        std::fs::write(root.join("scripts/control-plane.py"), "import json, os, sys\nassert sys.argv[1:] == ['boundary', 'fixture-boundary']\nv=json.load(open(os.environ['CONTROL_PLANE_CONFIG']))\nif v.get('owner_denied'): sys.exit(1)\nprint(json.dumps(v))\n").unwrap();
        let fixture = Self { root };
        fixture.set(json!({"approved": true, "approval": "fixture only", "package": package, "version": env!("CARGO_PKG_VERSION"), "kind": kind}));
        fixture
    }
    pub fn set(&self, entry: Value) {
        std::fs::write(
            self.root.join("config.json"),
            serde_json::to_vec(&entry).unwrap(),
        )
        .unwrap();
    }
    pub fn entry(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.root.join("config.json")).unwrap()).unwrap()
    }
    pub fn boundary(&self) -> jcode_harness_api::ManagedBoundary {
        jcode_harness_api::ManagedBoundary::new(self.root.join("config.json"), "fixture-boundary")
    }
}
impl Drop for OwnerFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
