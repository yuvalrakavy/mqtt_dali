//! Shared pure scalar projections; MQTT publication stays on its BridgeKit worker.
use super::*;

pub(super) fn intent(
    values: &PropertyMap,
    representation: Option<crate::config::ColorRepresentation>,
) -> Result<output::WriteIntent, OpError> {
    if let Some(name) = values.keys().find(|name| {
        !matches!(name.as_str(), "PowerState" | "Brightness") && !super::colour::is_property(name)
    }) {
        return Err(OpError::Unsupported(format!(
            "unknown output property: {name}"
        )));
    }
    let power = values
        .get("PowerState")
        .map(|value| {
            value
                .as_bool()
                .ok_or_else(|| OpError::Rejected("PowerState must be a JSON bool".into()))
        })
        .transpose()?;
    let brightness = values
        .get("Brightness")
        .map(|value| {
            value
                .as_f64()
                .ok_or_else(|| OpError::Rejected("Brightness must be a JSON number".into()))
        })
        .transpose()?;
    let base = if power.is_some() || brightness.is_some() {
        Some(
            crate::dali::gear::Intent::new(power, brightness)
                .map_err(|error| OpError::Rejected(error.to_string()))?,
        )
    } else {
        None
    };
    match (base, super::colour::intent(values, representation)?) {
        (Some(base), Some(colour)) => Ok(output::WriteIntent::Combined(base, colour)),
        (Some(base), None) => Ok(output::WriteIntent::Base(base)),
        (None, Some(colour)) => Ok(output::WriteIntent::Colour(colour)),
        (None, None) => Err(OpError::Rejected(
            "at least one output property is required".into(),
        )),
    }
}

pub(super) fn lifecycle(snapshot: &Snapshot, bus: u8) -> bool {
    matches!(snapshot.phase, Phase::Ready | Phase::Writing)
        && snapshot
            .model
            .inventory()
            .buses
            .iter()
            .any(|value| value.bus == bus && value.enabled)
        && matches!(&snapshot.hardware, Hardware::Ready { buses, .. }
            if buses.iter().any(|value| value.bus == bus && value.status == 2))
}

/// Controller-level live metadata. It never borrows fixture presence or the
/// hardware owner's fallback query of an unconfigured port as bus evidence.
pub(super) fn bus_health(snapshot: &Snapshot) -> ContextualState {
    let inventory = snapshot.model.inventory();
    let mut configured: Vec<_> = inventory.buses.iter().collect();
    configured.sort_unstable_by_key(|bus| bus.bus);
    let rows = configured
        .into_iter()
        .map(|bus| {
            let (health, code) = if !bus.enabled {
                ("disabled", None)
            } else if matches!(snapshot.phase, Phase::Stopping | Phase::Closed) {
                ("unavailable", None)
            } else {
                match &snapshot.hardware {
                    Hardware::Ready { buses, .. } => {
                        let code = buses
                            .iter()
                            .find(|sample| sample.bus == bus.bus)
                            .map(|sample| sample.status);
                        (
                            match code {
                                Some(0) => "no_bus_power",
                                Some(1) => "short_to_positive",
                                Some(2) => "ok",
                                _ => "unknown",
                            },
                            code,
                        )
                    }
                    Hardware::Unavailable { .. } | Hardware::Closed | Hardware::ResetRequired => {
                        ("unavailable", None)
                    }
                    Hardware::NotStarted
                    | Hardware::Connecting
                    | Hardware::Initializing
                    | Hardware::Resynchronizing
                    | Hardware::WaitingLateReply { .. } => ("unknown", None),
                }
            };
            serde_json::json!({"BusNumber": bus.bus, "Health": health, "StatusCode": code})
        })
        .collect();
    let context = RequestContext::new(format!(
        "{}.{}",
        inventory.inventory_epoch, inventory.revision
    ))
    .expect("validated controller token")
    .with_traceparent(None);
    ContextualState::new(
        TargetState::new(
            routing::BUS_HEALTH_TARGET,
            PropertyMap::from_iter([("Buses".into(), Value::Array(rows))]),
        ),
        context,
    )
}

pub(super) fn projections(snapshot: &Snapshot) -> Vec<ContextualState> {
    let table = routing::generations(&snapshot.model);
    let mut states: Vec<_> = snapshot
        .model
        .projections()
        .into_iter()
        .filter_map(|projection| {
            let crate::inventory::Location::Output { bus, .. } = projection.location else {
                return None;
            };
            let token = &table.targets[&projection.target];
            let observation = snapshot
                .outputs
                .get(&projection.target)
                .filter(|value| value.context.generation() == Some(token.as_str()));
            let quality = match observation {
                None => "unobserved",
                Some(_) if !lifecycle(snapshot, bus) => "stale",
                Some(value) => match value.quality {
                    output::Quality::Current => "current",
                    output::Quality::Partial => "partial",
                    output::Quality::Unavailable => "unavailable",
                    output::Quality::Stale => "stale",
                },
            };
            // Wire Available is reachability: whether the gear answered the most
            // recent query of it, unknown until it has been asked. How fresh and
            // complete the reading is belongs to Quality, which alone gates the
            // control values below. Nothing answers on a bus that cannot be used.
            let available = match observation {
                _ if !lifecycle(snapshot, bus) => Value::Bool(false),
                None => Value::Null,
                Some(value) => Value::Bool(value.answered()),
            };
            let controls = observation
                .filter(|_| quality == "current")
                .and_then(|value| Some((value.power()?, value.brightness()?)));
            let mut values = PropertyMap::from_iter([
                ("Available".into(), available),
                ("Quality".into(), Value::String(quality.into())),
            ]);
            if let Some((power, brightness)) = controls {
                values.insert("PowerState".into(), Value::Bool(power));
                values.insert("Brightness".into(), Value::from(brightness));
            }
            project_fixture_status(&mut values, observation, lifecycle(snapshot, bus));
            for (name, kind) in [("SwitchingSupported", 7), ("EmergencySupported", 1)] {
                let support = observation
                    .filter(|sample| {
                        lifecycle(snapshot, bus) && sample.quality != output::Quality::Stale
                    })
                    .and_then(|sample| {
                        crate::dali::emergency::supports(&sample.device_types, kind)
                    });
                values.insert(name.into(), support.map_or(Value::Null, Value::Bool));
            }
            super::colour::project(
                &mut values,
                projection.color_representation,
                observation,
                lifecycle(snapshot, bus),
            );
            let context = match observation.filter(|_| quality != "stale") {
                Some(value) => value.context.clone(),
                None => RequestContext::new(token.clone())
                    .expect("validated target token")
                    .with_traceparent(None),
            };
            Some(ContextualState::new(
                TargetState::new(projection.target, values),
                context,
            ))
        })
        .chain(super::super::input::projections(snapshot))
        .chain(super::group::projections(snapshot))
        .collect();
    let mut feedback: std::collections::BTreeMap<_, _> =
        super::super::input::feedback::cache::projections(snapshot)
            .into_iter()
            .map(|s| (s.state.target.clone(), s))
            .collect();
    // Preserve the existing output/input/group order; append new module rows.
    for state in &mut states {
        if let Some(added) = feedback.remove(&state.state.target) {
            state.state.values.extend(added.state.values);
            state.context = added.context;
        }
    }
    states.extend(feedback.into_values());
    states
}

pub(super) fn accepted(
    snapshot: &Snapshot,
    target: &str,
    observation: &output::Observation,
) -> Result<ContextualState, OpError> {
    let projection = projections(snapshot)
        .into_iter()
        .find(|value| value.state.target == target);
    accept_projected(snapshot, target, observation, projection)
}

pub(super) fn accept_projected(
    snapshot: &Snapshot,
    target: &str,
    observation: &output::Observation,
    projection: Option<ContextualState>,
) -> Result<ContextualState, OpError> {
    if !lifecycle(snapshot, observation.bus)
        || observation.quality == output::Quality::Stale
        || snapshot.outputs.get(target) != Some(observation)
    {
        return Err(OpError::Rejected(
            "output evidence changed before MQTT completion".into(),
        ));
    }
    let mut state = projection
        .filter(|value| value.context.generation() == observation.context.generation())
        .ok_or_else(|| OpError::Rejected("output mapping changed before MQTT completion".into()))?;
    state.context = observation.context.clone();
    Ok(state)
}

pub(super) struct Watcher {
    snapshots: watch::Receiver<Option<Snapshot>>,
    report: Reporter,
    #[cfg(test)]
    pause: Option<std::sync::Arc<super::super::tests::Pause>>,
}
impl Watcher {
    pub(super) fn new(snapshots: watch::Receiver<Option<Snapshot>>, report: Reporter) -> Self {
        Self {
            snapshots,
            report,
            #[cfg(test)]
            pause: None,
        }
    }
    #[cfg(test)]
    pub(super) fn with_pause(
        mut self,
        pause: Option<std::sync::Arc<super::super::tests::Pause>>,
    ) -> Self {
        self.pause = pause;
        self
    }
    pub(super) async fn run(mut self) {
        loop {
            let snapshot = self.snapshots.borrow_and_update().clone();
            if let Some(snapshot) = snapshot {
                for state in std::iter::once(bus_health(&snapshot)).chain(projections(&snapshot)) {
                    // The driver also reports on this worker. Only the SDK owns
                    // the publication cache; a helper-local skip cache can miss
                    // a physical return after a newer driver report.
                    self.report.state_with_context(
                        &state.state.target,
                        state.state.values,
                        false,
                        &state.context,
                    );
                }
                if matches!(snapshot.phase, Phase::Stopping | Phase::Closed) {
                    return;
                }
            }
            #[cfg(test)]
            if let Some(pause) = &self.pause {
                pause.point().await;
            }
            // WAIT: v2-mqtt-observations
            if self.snapshots.changed().await.is_err() {
                return;
            }
        }
    }
}

/// Status is independently readable when actual-level evidence is partial.
fn project_fixture_status(
    values: &mut PropertyMap,
    observation: Option<&output::Observation>,
    live: bool,
) {
    use crate::dali::gear::{QueryReply, QueryValue, Status};
    let quality = match observation {
        None => "unobserved",
        Some(value) if !live || value.quality == output::Quality::Stale => "stale",
        Some(value) if matches!(value.status, Some(QueryReply::Value(QueryValue::Status(_)))) => {
            "current"
        }
        Some(_) => "unavailable",
    };
    let status = observation
        .filter(|_| quality == "current")
        .and_then(|value| match value.status {
            Some(QueryReply::Value(QueryValue::Status(status))) => Some(status),
            _ => None,
        });
    values.insert("FixtureStatusQuality".into(), Value::from(quality));
    values.insert(
        "FixtureStatusRaw".into(),
        status
            .map(Status::raw)
            .map(Value::from)
            .unwrap_or(Value::Null),
    );
    // Explicit nulls clear prior merged SDK State when evidence is no longer current.
    for (name, value) in [
        ("GearFailure", status.map(Status::gear_failure)),
        ("LampFailure", status.map(Status::lamp_failure)),
        ("LampOn", status.map(Status::lamp_on)),
        ("LimitError", status.map(Status::limit_error)),
        ("FadeRunning", status.map(Status::fade_running)),
        ("ResetState", status.map(Status::reset_state)),
        (
            "MissingShortAddress",
            status.map(Status::missing_short_address),
        ),
        ("PowerFailure", status.map(Status::power_failure)),
    ] {
        values.insert(name.into(), value.map(Value::Bool).unwrap_or(Value::Null));
    }
}
