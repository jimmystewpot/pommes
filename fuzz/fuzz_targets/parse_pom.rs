#![no_main]

use libfuzzer_sys::fuzz_target;
use pommes::{parse_reader, InterpolationLimits, ParseLimits, PropertyContext};

fuzz_target!(|data: &[u8]| {
    let parse_limits = ParseLimits::default();
    if let Ok(project) = parse_reader(data, &parse_limits) {
        let ctx = PropertyContext::from_project(&project);
        let interp_limits = InterpolationLimits::default();

        if let Some(group_id) = project.group_id.as_deref() {
            let _ = ctx.resolve(group_id, &interp_limits);
        }
        let _ = ctx.resolve(&project.artifact_id, &interp_limits);
        if let Some(version) = project.version.as_deref() {
            let _ = ctx.resolve(version, &interp_limits);
        }

        if let Some(deps) = project.dependencies.as_ref() {
            for dep in &deps.dependencies {
                let _ = ctx.resolve(&dep.group_id, &interp_limits);
                let _ = ctx.resolve(&dep.artifact_id, &interp_limits);
                if let Some(version) = dep.version.as_deref() {
                    let _ = ctx.resolve(version, &interp_limits);
                }
            }
        }

        if let Some(dm) = project.dependency_management.as_ref() {
            if let Some(deps) = dm.dependencies.as_ref() {
                for dep in &deps.dependencies {
                    let _ = ctx.resolve(&dep.group_id, &interp_limits);
                    let _ = ctx.resolve(&dep.artifact_id, &interp_limits);
                    if let Some(version) = dep.version.as_deref() {
                        let _ = ctx.resolve(version, &interp_limits);
                    }
                }
            }
        }
    }
});
