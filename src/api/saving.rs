//! Some requests are rare and promise to last. Their client hears of success
//! only after the change is in the store. Everybody else is served meanwhile.
use super::{
    error,
    networks::{self, Internal},
    Http, Pending, Reply, State,
};
use serde_json::{json, Value};
use std::{cell::RefCell, rc::Rc};

/// The answer, once there is one.
pub(super) type Later = Rc<RefCell<Option<Reply>>>;

pub(super) enum Step {
    /// Nobody can use the network before it is saved.
    AddNetwork(String, Internal),
    /// It returns if its record cannot be deleted.
    RemoveNetwork(String, Internal),
    /// The container has its new name already. This is the old one.
    Rename(String, Option<Box<str>>),
}

pub(super) struct Saving {
    ticket: u64,
    step: Step,
    answer: Later,
}

impl State {
    /// Without a ticket, there is nothing to wait for.
    pub(super) fn after_saving(&mut self, ticket: Option<u64>, step: Step) -> Reply {
        let Some(ticket) = ticket else {
            return self.conclude(step, true);
        };
        let answer = Later::default();
        self.saving.push(Saving {
            ticket,
            step,
            answer: answer.clone(),
        });
        Reply::Wait(Pending::Saved(answer))
    }

    pub(super) fn saved(&mut self, results: Vec<(u64, bool)>) {
        for (ticket, done) in results {
            let found = self.saving.iter().position(|s| s.ticket == ticket);
            if let Some(index) = found {
                let saving = self.saving.remove(index);
                let reply = self.conclude(saving.step, done);
                saving.answer.replace(Some(reply));
            }
        }
    }

    fn conclude(&mut self, step: Step, done: bool) -> Reply {
        match step {
            Step::AddNetwork(name, network) if done => {
                let id = network.id.clone();
                self.bridges.insert(name, network);
                Http(201, json!({"Id":id,"Warning":""}))
            }
            Step::AddNetwork(_, network) => {
                // Whether it was saved is unknown if the writer ended.
                self.records.forget_network(&network.id);
                error(500, "could not save the network, check the store")
            }
            Step::RemoveNetwork(..) if done => Http(204, Value::Null),
            Step::RemoveNetwork(name, network) => {
                self.bridges.insert(name, network);
                error(500, "could not remove the network, check the store")
            }
            Step::Rename(id, old) => {
                let Some(container) = self.jobs.get_mut(&id) else {
                    return error(404, "container removed");
                };
                if done {
                    if let Some(name) = &container.custom_name {
                        container.events.rename(name);
                    }
                    return Http(204, Value::Null);
                }
                container.custom_name = old;
                container.changed();
                let name = container.custom_name.as_deref();
                if let Err(e) = networks::rename(&mut container.job.network, name) {
                    eprintln!("bolt: restoring the network names of container {id}: {e:#}");
                }
                error(500, "could not save the new name, check the store")
            }
        }
    }

    /// Names that a pending change needs, whatever its outcome.
    pub(super) fn network_name_reserved(&self, wanted: &str) -> bool {
        self.saving.iter().any(|saving| match &saving.step {
            Step::AddNetwork(name, _) | Step::RemoveNetwork(name, _) => name == wanted,
            Step::Rename(..) => false,
        })
    }

    pub(super) fn container_name_reserved(&self, wanted: &str) -> bool {
        self.saving.iter().any(|saving| match &saving.step {
            Step::Rename(_, old) => old.as_deref() == Some(wanted),
            _ => false,
        })
    }
}
