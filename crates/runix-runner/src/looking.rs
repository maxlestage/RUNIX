//! What the machine can run, looked at again while its agent runs: a Docker stopped or
//! installed, a tool updated. The server is told when it changed.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use runix_runner_agent::{AGENT, Capability, Profile, pools_after, tools};

use crate::protocol::{Register, Tools};
use crate::{Aside, Bell};

/// How often all the tools are looked at, between jobs: some take seconds to answer
/// (those of Xcode).
const TOOLS: Duration = Duration::from_secs(600);

/// The most Docker is left unlooked at.
const DOCKER: Duration = Duration::from_secs(30);

type Found = (Vec<Capability>, Option<Vec<String>>);

pub(crate) struct Looking {
    now: Tools,
    /// As the server was last told; none: it is told again.
    told: Option<Tools>,
    platform: String,
    docker_every: Duration,
    docker_at: Instant,
    tools_at: Instant,
    /// The tools that did not answer the last time, though they did before: gone at the
    /// second. A loaded machine misses one.
    missed: HashMap<String, u32>,
    /// Each on its own: a tool that is slow to answer does not hide that Docker stopped.
    looking_at_docker: Option<Aside<Found>>,
    looking_at_tools: Option<Aside<Found>>,
}

impl Looking {
    /// For an agent the server counts as lost after `lost`; none when `profile` is not
    /// what the agent found on this machine.
    pub(crate) fn at(profile: &Profile, lost: Duration) -> Option<Looking> {
        if !profile.has(AGENT) || profile.machine.execution != "real" {
            return None;
        }
        let docker_every = lost.clamp(Duration::from_secs(1), DOCKER);
        Some(Looking {
            now: Tools {
                capabilities: profile.capabilities.clone(),
                simulators: profile.simulators.clone(),
            },
            told: None,
            platform: profile.machine.platform.clone(),
            docker_every,
            docker_at: Instant::now() + docker_every,
            tools_at: Instant::now() + TOOLS,
            missed: HashMap::new(),
            looking_at_docker: None,
            looking_at_tools: None,
        })
    }

    /// Looks at what is due, on a thread of its own; all of it only while the machine is
    /// `idle`. What changed is said.
    pub(crate) fn look(&mut self, idle: bool, bell: &Arc<Bell>, say: &dyn Fn(&str)) {
        let over = [&mut self.looking_at_docker, &mut self.looking_at_tools]
            .map(|doing| doing.take_if(|d| d.is_over()));
        for done in over.into_iter().flatten() {
            let Ok((found, simulators)) = done.join() else {
                continue;
            };
            let all = simulators.is_some();
            let sure = self.take(found, say);
            if let Some(simulators) = simulators
                && sure
            {
                self.now.simulators = simulators;
            }
            // Looked at again soon, before it is said to be gone.
            if !sure {
                let soon = Instant::now() + self.docker_every / 3;
                if all {
                    self.tools_at = soon;
                } else {
                    self.docker_at = soon;
                }
            }
        }
        let now = Instant::now();
        if idle && now >= self.tools_at && self.looking_at_tools.is_none() {
            self.tools_at = now + TOOLS;
            let platform = self.platform.clone();
            self.looking_at_tools = Some(Aside::start(bell, move || {
                let (mut found, simulators) = tools::detect(&platform);
                // Looked at on its own, more often.
                found.retain(|c| c.name != tools::DOCKER);
                (found, Some(simulators))
            }));
        }
        if now >= self.docker_at && self.looking_at_docker.is_none() {
            self.docker_at = now + self.docker_every;
            // Without Git, it is given no job: seen as soon as it is installed.
            let git = self.lacks(tools::GIT);
            self.looking_at_docker = Some(Aside::start(bell, move || {
                let mut found = vec![tools::docker()];
                found.extend(git.then(tools::git));
                (found, None)
            }));
        }
    }

    /// Takes what was found; whether all of it is sure.
    fn take(&mut self, found: Vec<Capability>, say: &dyn Fn(&str)) -> bool {
        let mut sure = true;
        for c in found {
            let Some(known) = self.now.capabilities.iter_mut().find(|k| k.name == c.name) else {
                self.now.capabilities.push(c);
                continue;
            };
            if known.available && !c.available {
                let missed = self.missed.entry(c.name.clone()).or_insert(0);
                *missed += 1;
                if *missed < 2 {
                    sure = false;
                    continue;
                }
            }
            self.missed.remove(&c.name);
            if *known == c {
                continue;
            }
            if known.available != c.available || c.available {
                say(&format!(
                    "{}: {}{}",
                    c.name,
                    if c.available { "" } else { "gone: " },
                    c.detail
                ));
            }
            *known = c;
        }
        sure
    }

    /// Docker does not answer any more: a job in a container cannot start.
    pub(crate) fn no_docker(&self) -> bool {
        self.lacks(tools::DOCKER)
    }

    fn lacks(&self, name: &str) -> bool {
        (self.now.capabilities.iter()).any(|c| c.name == name && !c.available)
    }

    /// What the server is to be told with the next heartbeat, if anything.
    pub(crate) fn news(&self) -> Option<Tools> {
        (self.told.as_ref() != Some(&self.now)).then(|| self.now.clone())
    }

    pub(crate) fn told(&mut self, told: Option<Tools>) {
        self.told = told.or(self.told.take());
    }

    /// The agent registers again: as its machine is now.
    pub(crate) fn update(&self, register: &mut Register) {
        let profile = &mut register.profile;
        profile.pools = pools_after(
            &profile.machine.platform,
            &profile.pools,
            &profile.capabilities,
            &self.now.capabilities,
        );
        profile.capabilities.clone_from(&self.now.capabilities);
        profile.simulators.clone_from(&self.now.simulators);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn capability(name: &str, available: bool, detail: &str) -> Capability {
        Capability {
            name: name.into(),
            available,
            detail: detail.into(),
        }
    }

    #[test]
    fn docker_is_looked_at_while_a_tool_is_slow_to_answer() {
        let profile = runix_runner_agent::detect(&std::env::temp_dir());
        let mut looking = Looking::at(&profile, Duration::from_secs(1)).unwrap();
        let bell = Arc::new(Bell::default());
        let (answers, slow) = std::sync::mpsc::channel::<()>();
        looking.looking_at_tools = Some(Aside::start(&bell, move || {
            let _ = slow.recv();
            (Vec::new(), Some(Vec::new()))
        }));
        looking.docker_at = Instant::now();
        looking.look(true, &bell, &|_| {});
        assert!(looking.looking_at_docker.is_some());
        assert!(looking.looking_at_tools.is_some());
        let _ = answers.send(());
    }

    #[test]
    fn a_tool_is_gone_at_the_second_miss_and_back_at_once() {
        let mut profile = runix_runner_agent::detect(&std::env::temp_dir());
        for c in &mut profile.capabilities {
            if c.name == tools::DOCKER {
                *c = capability("docker", true, "Docker 29");
            }
        }
        let mut looking = Looking::at(&profile, Duration::from_secs(30)).unwrap();
        // The server is told the first time, whatever it knows; then when it changed.
        let first = looking.news();
        assert!(first.is_some());
        looking.told(first);
        assert!(looking.news().is_none());
        let said = RefCell::new(Vec::new());
        let say = |text: &str| said.borrow_mut().push(text.to_owned());
        let gone = || vec![capability("docker", false, "Docker does not answer here")];
        assert!(!looking.take(gone(), &say));
        assert!(!looking.no_docker() && looking.news().is_none());
        assert!(looking.take(gone(), &say));
        assert!(looking.no_docker() && looking.news().is_some());
        assert!(looking.take(vec![capability("docker", true, "Docker 30")], &say));
        assert!(!looking.no_docker());
        // A miss, then an answer: nothing is said, and it is counted from the first again.
        assert!(!looking.take(gone(), &say));
        assert!(looking.take(vec![capability("docker", true, "Docker 30")], &say));
        assert!(!looking.take(gone(), &say));
        assert_eq!(
            *said.borrow(),
            [
                "docker: gone: Docker does not answer here",
                "docker: Docker 30"
            ]
        );
        // The pools that rest on it follow; those the owner of the machine named stay.
        let mut register = Register {
            token: String::new(),
            name: "box".into(),
            capacity: 1,
            profile: profile.clone(),
            organisations: Vec::new(),
            projects: Vec::new(),
            secret: None,
        };
        register.profile.pools.push("mine".into());
        assert!(looking.take(gone(), &say));
        looking.update(&mut register);
        assert!(register.profile.pools.contains(&"mine".to_owned()));
        assert!(!register.profile.pools.contains(&"linux-heavy".to_owned()));
        // A profile written by hand is not that of this machine.
        profile.capabilities.clear();
        assert!(Looking::at(&profile, Duration::from_secs(30)).is_none());
    }
}
