//! Shared set-up of the broker's tests.

use std::path::Path;

use mm_agent_core::task::DataClass;

use super::policy::{save_project, Profile, Project, Record, Training};

pub(crate) fn home() -> crate::testing::TestDir {
    crate::testing::TestDir::lazy("mm-broker")
}

pub(crate) fn provider(home: &Path, id: &str, base_url: &str, record: Record) {
    let state = home.join("providers.json");
    let mut st = crate::cloud::load(home);
    st.providers.push(crate::cloud::Provider {
        id: id.into(),
        name: id.into(),
        base_url: base_url.into(),
        kind: "openai".into(),
        broker: record,
        ..Default::default()
    });
    crate::cloud::write_json(&state, &st, false).unwrap();
}

/// Allow `provider` for `project`, switched on and covering `class`, free, keeping nothing and not training (so a
/// trusted project may use it); its limits and locality stay.
pub(crate) fn allow(home: &Path, project: &str, provider: &str, class: DataClass) {
    let mut record = crate::cloud::load(home).provider(provider).unwrap().broker.clone();
    record.enabled = true;
    record.free = true;
    record.policy.retention_days = Some(0);
    record.policy.trains_on_data = Training::No;
    record.policy.max_data_class = Some(class);
    crate::cloud::set_record(home, provider, record).unwrap();
    let mut p = super::policy::projects(home)
        .unwrap()
        .into_iter()
        .find(|p| p.id == project)
        .unwrap_or_else(|| Project::new(project, class));
    p.profile = Some(Profile::Trusted);
    p.allowed_providers.insert(provider.into());
    save_project(home, p).unwrap();
}
