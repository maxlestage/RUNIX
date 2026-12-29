//! RUNIX on Kubernetes: the manifests of a server and its agents, to `kubectl apply`.
//!
//! - the **server**: one replica (`Recreate`: never two on one data folder), its files
//!   on a volume of its own (a `PersistentVolumeClaim`), ready and alive when
//!   `/health` answers, behind a `Service` named `runix`; its state in PostgreSQL
//!   when a secret gives its address;
//! - the **agents**: as many replicas as asked, each one an agent named after its pod,
//!   that joins the server through the service and runs the jobs that a Linux machine
//!   without Docker can run, in its own working folder;
//! - the token: a secret made apart (`kubectl create secret generic`), never written in
//!   the manifests.
//!
//! Each container runs as the user of the image (not root), without privilege
//! escalation nor capabilities, on a read-only root filesystem (its folders are
//! volumes), within limits of CPU and memory, without the token of the Kubernetes API:
//! `runix iac` finds nothing to say about them.

use std::fmt::Write as _;

/// What the manifests are made of.
#[derive(Clone, Debug)]
pub struct Options {
    pub namespace: String,
    /// The image of RUNIX, with its tag (built from the `Dockerfile` of the repository).
    pub image: String,
    /// That of the agents, when it is not the same: one with a compiler (the target
    /// `agent` of the `Dockerfile`), or what else their jobs need.
    pub agent_image: Option<String>,
    /// The secret whose `token` is the token of the server.
    pub secret: String,
    /// The secret whose `url` is the address of the PostgreSQL database, if any.
    pub database_secret: Option<String>,
    /// The size of the volume of the server.
    pub storage: String,
    pub agents: u32,
    /// The jobs each agent runs at once.
    pub capacity: u32,
    /// The limits of each agent.
    pub agent_cpu: String,
    pub agent_memory: String,
}

/// The user of the image (see the `Dockerfile`).
const USER: u32 = 10001;
const PORT: u16 = 7878;
/// The home of the user of the image: the files of the server, or of the jobs of an agent.
const HOME: &str = "/var/lib/runix";

/// A name Kubernetes accepts for a namespace or a secret (a DNS label).
fn label(what: &str, name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && name.len() <= 63
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !name.starts_with('-')
        && !name.ends_with('-');
    if ok {
        Ok(())
    } else {
        Err(format!(
            "{what} `{name}`: lowercase letters, digits and `-`, 63 at most"
        ))
    }
}

/// An image with its tag.
fn image(name: &str) -> Result<(), String> {
    let tag = (name.rsplit('/').next()).and_then(|last| last.split_once(':'));
    if name.contains(char::is_whitespace)
        || !matches!(tag, Some((_, t)) if !t.is_empty() && t != "latest")
    {
        return Err(format!(
            "image `{name}`: with its tag (runix:0.1.0), not `latest`: what runs would change with it"
        ));
    }
    Ok(())
}

/// A quantity of Kubernetes: digits, then a unit (`2`, `500m`, `4Gi`).
fn quantity(what: &str, text: &str) -> Result<(), String> {
    let digits = text.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let unit = &text[digits.len()..];
    let units = ["", "m", "k", "M", "G", "T", "Ki", "Mi", "Gi", "Ti"];
    if !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit() || c == '.')
        && units.contains(&unit)
    {
        Ok(())
    } else {
        Err(format!(
            "{what} `{text}`: a quantity of Kubernetes (`2`, `500m`, `4Gi`)"
        ))
    }
}

/// The manifests, as one YAML stream; refused when an option is not one Kubernetes takes.
pub fn manifests(o: &Options) -> Result<String, String> {
    label("namespace", &o.namespace)?;
    label("secret", &o.secret)?;
    if let Some(database) = &o.database_secret {
        label("database secret", database)?;
    }
    let agent_image = o.agent_image.as_ref().unwrap_or(&o.image);
    image(&o.image)?;
    image(agent_image)?;
    quantity("storage", &o.storage)?;
    quantity("agent cpu", &o.agent_cpu)?;
    quantity("agent memory", &o.agent_memory)?;
    if o.capacity == 0 {
        return Err("capacity: an agent runs at least one job".into());
    }
    let version = env!("CARGO_PKG_VERSION");
    let ns = &o.namespace;
    let labels = |component: &str| {
        format!(
            "app.kubernetes.io/name: runix\n    app.kubernetes.io/component: {component}\n    app.kubernetes.io/version: \"{version}\""
        )
    };
    // The security of every container of RUNIX.
    let security = format!(
        "          securityContext:
            runAsNonRoot: true
            runAsUser: {USER}
            runAsGroup: {USER}
            allowPrivilegeEscalation: false
            readOnlyRootFilesystem: true
            capabilities:
              drop: [ALL]
            seccompProfile:
              type: RuntimeDefault"
    );
    let token = format!(
        "            - name: RUNIX_TOKEN
              valueFrom:
                secretKeyRef:
                  name: {}
                  key: token",
        o.secret
    );
    let mut out = String::new();
    let _ = write!(
        out,
        "# RUNIX {version} on Kubernetes: a server and {agents} agent{s}.
# The token first: kubectl create secret generic {secret} --namespace {ns} --from-literal=token=...
---
apiVersion: v1
kind: Namespace
metadata:
  name: {ns}
  labels:
    app.kubernetes.io/name: runix
---
apiVersion: v1
kind: PersistentVolumeClaim
metadata:
  name: runix-server
  namespace: {ns}
  labels:
    {server_labels}
spec:
  accessModes: [ReadWriteOnce]
  resources:
    requests:
      storage: {storage}
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: runix-server
  namespace: {ns}
  labels:
    {server_labels}
spec:
  replicas: 1
  # Never two servers on one data folder.
  strategy:
    type: Recreate
  selector:
    matchLabels:
      app.kubernetes.io/name: runix
      app.kubernetes.io/component: server
  template:
    metadata:
      labels:
        app.kubernetes.io/name: runix
        app.kubernetes.io/component: server
    spec:
      automountServiceAccountToken: false
      securityContext:
        fsGroup: {USER}
      containers:
        - name: server
          image: {image}
          imagePullPolicy: IfNotPresent
          args: [server, --listen, \"0.0.0.0:{PORT}\", --data, {HOME}]
          env:
{token}{database}
          ports:
            - name: http
              containerPort: {PORT}
          readinessProbe:
            httpGet:
              path: /health
              port: http
            periodSeconds: 5
          livenessProbe:
            httpGet:
              path: /health
              port: http
            initialDelaySeconds: 10
            periodSeconds: 20
          resources:
            requests:
              cpu: 100m
              memory: 128Mi
            limits:
              cpu: \"1\"
              memory: 1Gi
{security}
          volumeMounts:
            - name: data
              mountPath: {HOME}
            - name: tmp
              mountPath: /tmp
      volumes:
        - name: data
          persistentVolumeClaim:
            claimName: runix-server
        - name: tmp
          emptyDir: {{}}
---
apiVersion: v1
kind: Service
metadata:
  name: runix
  namespace: {ns}
  labels:
    {server_labels}
spec:
  selector:
    app.kubernetes.io/name: runix
    app.kubernetes.io/component: server
  ports:
    - name: http
      port: {PORT}
      targetPort: http
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: runix-agent
  namespace: {ns}
  labels:
    {agent_labels}
spec:
  replicas: {agents}
  selector:
    matchLabels:
      app.kubernetes.io/name: runix
      app.kubernetes.io/component: agent
  template:
    metadata:
      labels:
        app.kubernetes.io/name: runix
        app.kubernetes.io/component: agent
    spec:
      automountServiceAccountToken: false
      securityContext:
        fsGroup: {USER}
      containers:
        - name: agent
          image: {agent_image}
          imagePullPolicy: IfNotPresent
          # Each agent is named after its pod.
          args: [agent, run, --server, \"http://runix.{ns}.svc:{PORT}\", --name, $(POD_NAME), --capacity, \"{capacity}\", --work, {HOME}/work]
          env:
            - name: POD_NAME
              valueFrom:
                fieldRef:
                  fieldPath: metadata.name
{token}
          resources:
            requests:
              cpu: 250m
              memory: 256Mi
            limits:
              cpu: \"{agent_cpu}\"
              memory: {agent_memory}
{security}
          volumeMounts:
            - name: home
              mountPath: {HOME}
            - name: tmp
              mountPath: /tmp
      volumes:
        # The sources and the files of its jobs, and the caches of its toolchains.
        - name: home
          emptyDir: {{}}
        - name: tmp
          emptyDir: {{}}
",
        agents = o.agents,
        s = if o.agents == 1 { "" } else { "s" },
        secret = o.secret,
        server_labels = labels("server"),
        agent_labels = labels("agent"),
        storage = o.storage,
        image = o.image,
        capacity = o.capacity,
        agent_cpu = o.agent_cpu,
        agent_memory = o.agent_memory,
        database = o.database_secret.as_ref().map_or(String::new(), |name| format!(
            "
            - name: RUNIX_DATABASE_URL
              valueFrom:
                secretKeyRef:
                  name: {name}
                  key: url"
        )),
    );
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> Options {
        Options {
            namespace: "runix".into(),
            image: "runix:0.1.0".into(),
            agent_image: None,
            secret: "runix".into(),
            database_secret: None,
            storage: "10Gi".into(),
            agents: 2,
            capacity: 1,
            agent_cpu: "2".into(),
            agent_memory: "4Gi".into(),
        }
    }

    fn objects(text: &str) -> Vec<serde_json::Value> {
        text.split("\n---\n")
            .skip(1)
            .map(|doc| serde_saphyr::from_str::<serde_json::Value>(doc).unwrap())
            .collect()
    }

    #[test]
    fn a_server_and_its_agents_that_runix_iac_finds_nothing_to_say_about() {
        let text = manifests(&options()).unwrap();
        let objects = objects(&text);
        let kinds: Vec<&str> = objects
            .iter()
            .map(|o| o["kind"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            [
                "Namespace",
                "PersistentVolumeClaim",
                "Deployment",
                "Service",
                "Deployment"
            ]
        );
        let (server, agent) = (&objects[2], &objects[4]);
        assert_eq!(server["spec"]["replicas"], 1);
        assert_eq!(server["spec"]["strategy"]["type"], "Recreate");
        // Probed where no token is asked for.
        let probe = &server["spec"]["template"]["spec"]["containers"][0]["readinessProbe"];
        assert_eq!(probe["httpGet"]["path"], "/health");
        assert_eq!(agent["spec"]["replicas"], 2);
        let args = &agent["spec"]["template"]["spec"]["containers"][0]["args"];
        assert_eq!(args[3], "http://runix.runix.svc:7878");
        assert_eq!(args[5], "$(POD_NAME)");
        // The token comes from its secret, and is nowhere in the manifests.
        let env = &server["spec"]["template"]["spec"]["containers"][0]["env"][0];
        assert_eq!(env["name"], "RUNIX_TOKEN");
        assert_eq!(env["valueFrom"]["secretKeyRef"]["name"], "runix");
        // The service leads to the server.
        assert_eq!(
            objects[3]["spec"]["selector"],
            server["spec"]["template"]["metadata"]["labels"]
        );
        let (findings, checked, _) = runix_security::iac::yaml_findings("runix.yaml", &text);
        assert!(findings.is_empty(), "{findings:#?}");
        assert!(checked >= 2, "{checked}");
    }

    #[test]
    fn with_a_database_its_address_comes_from_a_secret() {
        let text = manifests(&Options {
            database_secret: Some("runix-database".into()),
            agents: 1,
            ..options()
        })
        .unwrap();
        let objects = objects(&text);
        let env = &objects[2]["spec"]["template"]["spec"]["containers"][0]["env"];
        assert_eq!(env[1]["name"], "RUNIX_DATABASE_URL");
        assert_eq!(
            env[1]["valueFrom"]["secretKeyRef"]["name"],
            "runix-database"
        );
        assert!(text.contains("a server and 1 agent.\n"));
    }

    #[test]
    fn what_kubernetes_would_refuse_is_refused_here() {
        for (change, said) in [
            (
                Options {
                    image: "runix".into(),
                    ..options()
                },
                "with its tag",
            ),
            (
                Options {
                    image: "registry:5000/runix:latest".into(),
                    ..options()
                },
                "not `latest`",
            ),
            (
                Options {
                    agent_image: Some("runix-agent".into()),
                    ..options()
                },
                "image `runix-agent`: with its tag",
            ),
            (
                Options {
                    namespace: "CI Runners".into(),
                    ..options()
                },
                "namespace `CI Runners`",
            ),
            (
                Options {
                    agent_memory: "4 gigs".into(),
                    ..options()
                },
                "agent memory `4 gigs`",
            ),
            (
                Options {
                    capacity: 0,
                    ..options()
                },
                "capacity",
            ),
        ] {
            let e = manifests(&change).unwrap_err();
            assert!(e.contains(said), "{said}: {e}");
        }
        // The agents may have an image of their own.
        let own = manifests(&Options {
            agent_image: Some("runix-agent:0.1.0".into()),
            ..options()
        })
        .unwrap();
        assert_eq!(own.matches("image: runix:0.1.0\n").count(), 1);
        assert_eq!(own.matches("image: runix-agent:0.1.0\n").count(), 1);
        // A registry with a port is not a tag.
        assert!(
            manifests(&Options {
                image: "registry:5000/runix:0.1.0".into(),
                ..options()
            })
            .is_ok()
        );
    }
}
