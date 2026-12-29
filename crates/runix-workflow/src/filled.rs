//! What `${{ … }}` may hold, and where: anything else would stay in the text as it is
//! written, and fail in the middle of a job. It is refused when the workflow is read, with
//! what to write instead.

use std::collections::{HashSet, VecDeque};

use indexmap::IndexMap;

use crate::model::{Cache, Job, Scalar, Step};
use crate::{job_texts, parameters, references};

/// The variables RUNIX gives, for what others write as an expression.
const GIVEN: [(&str, &str); 15] = [
    ("branch", "RUNIX_BRANCH"),
    ("tag", "RUNIX_TAG"),
    ("github.sha", "RUNIX_COMMIT"),
    ("github.ref", "RUNIX_BRANCH"),
    ("github.ref_name", "RUNIX_BRANCH"),
    ("github.head_ref", "RUNIX_BRANCH"),
    ("github.base_ref", "RUNIX_TARGET_BRANCH"),
    ("github.event_name", "RUNIX_EVENT"),
    ("github.event.pull_request.number", "RUNIX_PULL_REQUEST"),
    ("github.repository", "RUNIX_PROJECT"),
    ("github.workflow", "RUNIX_PIPELINE"),
    ("github.workspace", "RUNIX_WORKSPACE"),
    ("github.job", "RUNIX_JOB"),
    ("github.run_id", "RUNIX_RUN"),
    ("github.run_number", "RUNIX_RUN"),
];

/// What to write instead of an expression that nothing fills in.
fn instead(name: &str) -> String {
    if let Some((_, variable)) = GIVEN.iter().find(|(known, _)| *known == name) {
        return format!("the steps have the variable {variable}");
    }
    let word = |name: &str| {
        !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    };
    match name.split_once('.') {
        Some(("secrets", secret)) if word(secret) => format!(
            "list it in the `secrets:` of the job (`secrets: [{secret}]`), its steps have it as the variable {secret}"
        ),
        Some(("env" | "vars", variable)) if word(variable) => {
            format!("the steps have the variable {variable}")
        }
        Some(("inputs", input)) if word(input) => format!(
            "declare it under `parameters:`, it is `${{{{ parameters.{input} }}}}`, and the variable {} in a command",
            parameters::variable(input)
        ),
        Some(("steps", output)) => match output.split_once(".outputs.") {
            Some((step, variable)) if word(step.trim()) && word(variable) => format!(
                "a step writes it in $RUNIX_ENV (`echo \"{variable}=...\" >> \"$RUNIX_ENV\"`), those after it have the variable {variable}"
            ),
            _ => other(),
        },
        Some(("needs" | "jobs", output)) => match output.split_once(".outputs.") {
            Some((job, variable)) if word(&job.replace('-', "_")) && word(variable) => format!(
                "job `{job}` gives it with `outputs: [{variable}]` (its steps write it in $RUNIX_ENV), the jobs that depend on it have the variable {variable}"
            ),
            _ => other(),
        },
        _ => other(),
    }
}

fn other() -> String {
    "only `${{ matrix.NAME }}` and `${{ parameters.NAME }}` are".to_owned()
}

/// The expressions of a job that nothing would fill in.
pub(crate) fn check(job: &Job, say: &mut dyn FnMut(String)) {
    let mut told: HashSet<String> = HashSet::new();
    let known = |name: &str| name.starts_with("matrix.") || name.starts_with(parameters::PREFIX);
    let commands: Vec<&str> = (job.steps.iter())
        .filter_map(|step| match step {
            Step::Run(run) => Some(run.run.as_str()),
            _ => None,
        })
        .chain(job.services.values().filter_map(|s| s.ready.as_deref()))
        .collect();
    let places: HashSet<*const u8> = commands.iter().map(|c| c.as_ptr()).collect();
    let declared = (job_texts(job).into_iter())
        .filter(|text| !places.contains(&text.as_ptr()))
        .flat_map(|text| references(text, ""));
    for name in declared.chain(commands.iter().flat_map(|c| read_by_a_shell(c))) {
        if !known(&name) && told.insert(name.clone()) {
            say(format!(
                "`${{{{ {name} }}}}` is not filled in: {}",
                instead(&name)
            ));
        }
    }

    let mut whole = |place: &str, text: &str, why: &str| {
        for name in references(text, "") {
            say(format!(
                "{place}: `${{{{ {name} }}}}`: nothing is filled in there{why}"
            ));
        }
    };
    if let Some(matrix) = &job.matrix {
        let why = ", as its values go into commands: a parameter is a variable of the steps (RUNIX_PARAMETER_NAME)";
        let mut of = |values: &IndexMap<String, Scalar>| {
            for value in values.values() {
                if let Scalar::Text(text) = value {
                    whole("matrix", text, why);
                }
            }
        };
        for values in [&matrix.include, &matrix.exclude, &matrix.allow_failures] {
            values.iter().for_each(&mut of);
        }
        for value in matrix.axes.values().flatten() {
            if let Scalar::Text(text) = value {
                whole("matrix", text, why);
            }
        }
    }
    let container = job.container.as_ref().and_then(|c| c.volumes());
    let services = job.services.values().map(|s| &s.volumes);
    for volume in container
        .into_iter()
        .chain(services)
        .flat_map(|v| v.values())
    {
        whole("volumes", volume.path(), "");
    }
    if let Some(Cache::Spec(cache)) = &job.cache {
        let inputs = cache.inputs.iter().flatten();
        // A value somebody gives a pipeline would choose what its cache is read from.
        for text in inputs.chain(&cache.directories).chain(&cache.key) {
            for name in references(text, parameters::PREFIX) {
                say(format!(
                    "cache: `${{{{ parameters.{name} }}}}`: only `${{{{ matrix.NAME }}}}` is filled in there"
                ));
            }
        }
    }
}

/// The expressions of a command that its shell would read, and fail on (`bad
/// substitution`): not those it is given between single quotes, after a `\`, in a comment
/// or in a here-document whose word is quoted, as in a command that writes the workflow of
/// another tool.
fn read_by_a_shell(command: &str) -> Vec<String> {
    let mut found = Vec::new();
    let bytes = command.as_bytes();
    // The here-documents that begin at the next line: their word, and if it is quoted.
    let mut waiting: VecDeque<(String, bool)> = VecDeque::new();
    let (mut single, mut double) = (false, false);
    let mut i = 0;
    while i < bytes.len() {
        let rest = &command.as_bytes()[i..];
        match bytes[i] {
            b'\'' if !double => single = !single,
            _ if single => {}
            b'\\' => i += 1,
            b'"' => double = !double,
            b'$' if rest.starts_with(b"${{") => {
                i += expression(&command[i..], &mut found);
                continue;
            }
            b'#' if !double && (i == 0 || bytes[i - 1].is_ascii_whitespace()) => {
                i += rest.iter().position(|b| *b == b'\n').unwrap_or(rest.len());
                continue;
            }
            b'<' if !double && rest.starts_with(b"<<<") => i += 2,
            b'<' if !double && rest.starts_with(b"<<") => {
                let (word, quoted, length) = here_document(&command[i + 2..]);
                if !word.is_empty() {
                    waiting.push_back((word, quoted));
                }
                i += 2 + length;
                continue;
            }
            b'\n' if !double => {
                i += 1;
                while let Some((word, quoted)) = waiting.pop_front() {
                    while i < bytes.len() {
                        let line = command[i..].split('\n').next().unwrap_or_default();
                        let end = line.trim_start_matches('\t').trim_end_matches('\r') == word;
                        let mut at = 0;
                        while !quoted && !end && at < line.len() {
                            match line.as_bytes()[at] {
                                b'\\' => at += 2,
                                b'$' if line.as_bytes()[at..].starts_with(b"${{") => {
                                    at += expression(&line[at..], &mut found);
                                }
                                _ => at += 1,
                            }
                        }
                        i += line.len() + 1;
                        if end {
                            break;
                        }
                    }
                }
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    found
}

/// Reads the expression a text begins with, and gives its length; that of `${{` when it has
/// no end.
fn expression(text: &str, found: &mut Vec<String>) -> usize {
    match text.find("}}") {
        Some(end) => {
            found.push(text[3..end].trim().to_owned());
            end + 2
        }
        None => 3,
    }
}

/// The word of a here-document, after its `<<`: the word, if it is quoted, and the length of
/// what was read.
fn here_document(text: &str) -> (String, bool, usize) {
    let after = text.strip_prefix('-').unwrap_or(text);
    let written = after.trim_start_matches([' ', '\t']);
    let end = written
        .find(|c: char| c.is_whitespace() || ";|&<>()".contains(c))
        .unwrap_or(written.len());
    let word = written[..end].replace(['\'', '"', '\\'], "");
    let quoted = word.len() < end;
    (word, quoted, text.len() - written.len() + end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_is_read_as_its_shell_reads_it() {
        for refused in [
            "echo ${{ x }}",
            "echo \"${{ x }}\"",
            "echo 'it is' ${{x}}",
            "echo \"it's ${{ x }}\"",
            "# it's a comment\necho ${{ x }}",
            "cat <<EOF\nit's ${{ x }}\nEOF\n",
            "cat <<'EOF' > a\n${{ y }}\nEOF\necho ${{ x }}",
            "cat <<-'EOF'\n\t${{ y }}\n\tEOF\necho ${{ x }}",
            "cat <<A <<'B'\n${{ x }}\nA\n${{ y }}\nB\n",
            "cat <<EOF\nit's\nEOF\necho '${{ y }}' \"${{ x }}\"",
            "cat <<< 'a' ${{ x }}",
            "echo é ${{ x }}",
        ] {
            assert_eq!(read_by_a_shell(refused), ["x"], "{refused}");
        }
        for left in [
            "echo '${{ x }}'",
            "echo \\${{ x }}",
            "echo \"\\${{ x }}\"",
            "echo a # ${{ x }}",
            "cat <<'EOF'\n${{ x }}\nEOF",
            "cat <<\"EOF\"\n${{ x }}\nEOF",
            "cat <<\\EOF\n${{ x }}\nEOF",
            "cat <<EOF\n\\${{ x }}\nEOF",
            "cat << 'EOF' | tee a\n${{ x }}\nEOF",
            "echo ${{ x",
            "echo ${x} {{ y }}",
            "echo é\\",
            "cat <<",
            "",
        ] {
            assert!(read_by_a_shell(left).is_empty(), "{left}");
        }
    }

    fn wrong(own: &str, step: &str) -> String {
        let source = format!(
            "parameters: {{ target: eu }}\njobs:\n  a:\n    runner: linux\n    {own}\n    steps: [{step}]\n"
        );
        (crate::parse(&source).err()).map_or(String::new(), |e| e.problems().join("\n"))
    }

    #[test]
    fn what_nothing_fills_in_is_refused_with_what_to_write() {
        let run = |text: &str| wrong("shell: sh", &format!("{{ run: 'echo {text}' }}"));
        for (text, told) in [
            (
                "${{ github.sha }}",
                "the steps have the variable RUNIX_COMMIT",
            ),
            (
                "${{ github.event.pull_request.number }}",
                "RUNIX_PULL_REQUEST",
            ),
            ("${{ branch }}", "RUNIX_BRANCH"),
            ("${{ secrets.TOKEN }}", "`secrets: [TOKEN]`"),
            (
                "${{ needs.the-build.outputs.VERSION }}",
                "job `the-build` gives it with `outputs: [VERSION]`",
            ),
            (
                "${{ steps.meta.outputs.tag }}",
                "a step writes it in $RUNIX_ENV",
            ),
            ("${{ needs.build.result }}", "only `${{ matrix.NAME }}`"),
            ("${{ env.HOME }}", "the variable HOME"),
            (
                "${{ inputs.target }}",
                "the variable RUNIX_PARAMETER_TARGET",
            ),
            ("${{ github.actor }}", "only `${{ matrix.NAME }}`"),
            ("${{ matirx.os }}", "only `${{ matrix.NAME }}`"),
            ("${{ secrets.A || secrets.B }}", "only `${{ matrix.NAME }}`"),
        ] {
            let said = run(text);
            let shown = format!("job `a`: `{text}` is not filled in: ");
            assert!(
                said.contains(&shown) && said.contains(told),
                "{text}: {said}"
            );
        }
        let twice = run("${{ github.sha }} ${{ github.sha }}");
        assert_eq!(twice.lines().count(), 1, "{twice}");
        for (own, step, told) in [
            (
                "env: { A: '${{ secrets.T }}' }",
                "checkout",
                "`secrets: [T]`",
            ),
            ("container: 'rust:${{ env.V }}'", "checkout", "variable V"),
            (
                "shell: sh",
                "{ artifact: { upload: a, name: '${{ github.sha }}' } }",
                "RUNIX_COMMIT",
            ),
            (
                "services: { db: { image: x, ready: 'a ${{ x }}' } }",
                "checkout",
                "is not filled in",
            ),
            (
                "matrix: { v: ['${{ parameters.target }}'] }",
                "checkout",
                "matrix: `${{ parameters.target }}`: nothing",
            ),
            (
                "matrix: { v: [1], include: [{ v: '${{ x }}' }] }",
                "checkout",
                "matrix: `${{ x }}`: nothing",
            ),
            (
                "cache: { directories: ['a-${{ parameters.target }}'] }",
                "checkout",
                "cache: `${{ parameters.target }}`: only `${{ matrix.NAME }}`",
            ),
            (
                "cache: { directories: ['a-${{ github.sha }}'] }",
                "checkout",
                "RUNIX_COMMIT",
            ),
            (
                "cache: { key: ['a-${{ matrix.v }}'], directories: [a] }",
                "checkout",
                "`matrix.v` is used, but the job has no matrix",
            ),
            (
                "matrix: { v: [a, ../b] }\n    cache: { directories: ['${{ matrix.v }}/out'] }",
                "checkout",
                "`../b/out` is not a folder of the workspace",
            ),
            (
                "container: { image: x, volumes: { a: '/${{ matrix.v }}' } }",
                "checkout",
                "volumes: `${{ matrix.v }}`: nothing",
            ),
        ] {
            let said = wrong(own, step);
            assert!(said.contains(told), "{own} {step}: {said}");
        }
        for (own, step) in [
            ("matrix: { v: [1] }", "{ run: 'echo ${{ matrix.v }}' }"),
            ("env: { A: '${{ parameters.target }}' }", "checkout"),
            (
                "matrix: { v: [a, b/c] }\n    cache: { inputs: ['${{ matrix.v }}/**'], directories: ['${{ matrix.v }}/out'], key: ['${{ matrix.v }}/lock'] }",
                "checkout",
            ),
            ("shell: sh", "{ run: \"echo '${{ github.sha }}'\" }"),
        ] {
            assert_eq!(wrong(own, step), "", "{own} {step}");
        }
    }
}
