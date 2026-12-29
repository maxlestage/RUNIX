//! Which licence a text is: what is left to know it by when a package only holds its
//! `LICENSE`, as every Go module does, and many Python packages.
//!
//! A text is a licence when it holds the whole of it, word for word (case, punctuation,
//! line breaks and the numbers of its clauses aside), and nothing else but who holds the
//! copyright and a title. A licence with a condition added to it is not that licence: it is
//! told as unknown, never as the one it looks like.

/// Any words, up to this many, where a licence names somebody (`…`).
const NAMED: usize = 24;

/// The words that may be beside a licence, but its lines of copyright: a title, a link.
const BESIDE: usize = 14;

/// The words of a line of copyright: its years, its holders.
const HOLDERS: usize = 30;

/// The short licences, whole.
const SHORT: [(&str, &str); 11] = [
    (
        "MIT",
        "Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the Software), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions: The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software. THE SOFTWARE IS PROVIDED AS IS, WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL … BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.",
    ),
    (
        "MIT-0",
        "Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the Software), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so. THE SOFTWARE IS PROVIDED AS IS, WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL … BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.",
    ),
    (
        "BSD-3-Clause",
        "Redistribution and use in source and binary forms, with or without modification, are permitted provided that the following conditions are met: Redistributions of source code must retain the above copyright notice, this list of conditions and the following disclaimer. Redistributions in binary form must reproduce the above copyright notice, this list of conditions and the following disclaimer in the documentation and/or other materials provided with the distribution. Neither … may be used to endorse or promote products derived from this software without specific prior written permission. THIS SOFTWARE IS PROVIDED BY … AS IS AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL … BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.",
    ),
    (
        "BSD-2-Clause",
        "Redistribution and use in source and binary forms, with or without modification, are permitted provided that the following conditions are met: Redistributions of source code must retain the above copyright notice, this list of conditions and the following disclaimer. Redistributions in binary form must reproduce the above copyright notice, this list of conditions and the following disclaimer in the documentation and/or other materials provided with the distribution. THIS SOFTWARE IS PROVIDED BY … AS IS AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL … BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.",
    ),
    (
        "ISC",
        "Permission to use, copy, modify, and/or distribute this software for any purpose with or without fee is hereby granted, provided that the above copyright notice and this permission notice appear in all copies. THE SOFTWARE IS PROVIDED AS IS AND … ALL WARRANTIES WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL … BE LIABLE FOR ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.",
    ),
    (
        "ISC",
        "Permission to use, copy, modify, and distribute this software for any purpose with or without fee is hereby granted, provided that the above copyright notice and this permission notice appear in all copies. THE SOFTWARE IS PROVIDED AS IS AND … ALL WARRANTIES WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL … BE LIABLE FOR ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.",
    ),
    (
        "0BSD",
        "Permission to use, copy, modify, and/or distribute this software for any purpose with or without fee is hereby granted. THE SOFTWARE IS PROVIDED AS IS AND … ALL WARRANTIES WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL … BE LIABLE FOR ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.",
    ),
    (
        "Unlicense",
        "This is free and unencumbered software released into the public domain. Anyone is free to copy, modify, publish, use, compile, sell, or distribute this software, either in source code form or as a compiled binary, for any purpose, commercial or non-commercial, and by any means. In jurisdictions that recognize copyright laws, the author or authors of this software dedicate any and all copyright interest in the software to the public domain. We make this dedication for the benefit of the public at large and to the detriment of our heirs and successors. We intend this dedication to be an overt act of relinquishment in perpetuity of all present and future rights to this software under copyright law. THE SOFTWARE IS PROVIDED AS IS, WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.",
    ),
    (
        "Zlib",
        "This software is provided as-is, without any express or implied warranty. In no event will … be held liable for any damages arising from the use of this software. Permission is granted to anyone to use this software for any purpose, including commercial applications, and to alter it and redistribute it freely, subject to the following restrictions: The origin of this software must not be misrepresented; you must not claim that you wrote the original software. If you use this software in a product, an acknowledgment in the product documentation would be appreciated but is not required. Altered source versions must be plainly marked as such, and must not be misrepresented as being the original software. This notice may not be removed or altered from any source distribution.",
    ),
    (
        "BSL-1.0",
        "Permission is hereby granted, free of charge, to any person or organization obtaining a copy of the software and accompanying documentation covered by this license (the Software) to use, reproduce, display, distribute, execute, and transmit the Software, and to prepare derivative works of the Software, and to permit third-parties to whom the Software is furnished to do so, all subject to the following: The copyright notices in the Software and this entire statement, including the above license grant, this restriction and the following disclaimer, must be included in all copies of the Software, in whole or in part, and all derivative works of the Software, unless such copies or derivative works are solely in the form of machine-executable object code generated by a source language processor. THE SOFTWARE IS PROVIDED AS IS, WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE, TITLE AND NON-INFRINGEMENT. IN NO EVENT SHALL THE COPYRIGHT HOLDERS OR ANYONE DISTRIBUTING THE SOFTWARE BE LIABLE FOR ANY DAMAGES OR OTHER LIABILITY, WHETHER IN CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.",
    ),
    // The notice its appendix gives to put in a file.
    (
        "Apache-2.0",
        "Licensed under the Apache License, Version 2.0 (the License); you may not use … except in compliance with the License. You may obtain a copy of the License at … www.apache.org/licenses/LICENSE-2.0 Unless required by applicable law or agreed to in writing, software distributed under the License is distributed on an AS IS BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied. See the License for the specific language governing permissions and limitations under the License.",
    ),
];

/// A long licence, known by where it starts and ends and by how many words it has.
struct Long {
    /// The licence of a package that holds this text and says no more: whether a later
    /// version may be chosen is said beside it, and the version of the text always holds.
    id: &'static str,
    start: &'static str,
    end: &'static str,
    /// Its words, from the first one of `start` to the last one before `end`.
    words: usize,
    /// How to apply it, which follows and ends the text: at most so many words.
    after: usize,
}

const TERMS: &str = "end of terms and conditions";

/// The end of how to apply the Apache licence, before the notice.
const APPLIED: &str = "for easier identification within third-party archives.";

const LONG: [Long; 8] = [
    Long {
        id: "Apache-2.0",
        start: "Apache License Version 2.0, January 2004",
        // Some leave out what follows, "end of terms and conditions" included.
        end: "of your accepting any such warranty or additional liability",
        words: 1378,
        after: 195,
    },
    Long {
        id: "GPL-2.0-only",
        start: "GNU GENERAL PUBLIC LICENSE Version 2, June 1991",
        end: TERMS,
        words: 2427,
        after: 470,
    },
    Long {
        id: "GPL-3.0-only",
        start: "GNU GENERAL PUBLIC LICENSE Version 3, 29 June 2007",
        end: TERMS,
        words: 5015,
        after: 445,
    },
    Long {
        id: "AGPL-3.0-only",
        start: "GNU AFFERO GENERAL PUBLIC LICENSE Version 3, 19 November 2007",
        end: TERMS,
        words: 4969,
        after: 370,
    },
    Long {
        id: "LGPL-2.1-only",
        start: "GNU LESSER GENERAL PUBLIC LICENSE Version 2.1, February 1999",
        end: TERMS,
        words: 3908,
        after: 345,
    },
    Long {
        id: "LGPL-3.0-only",
        start: "GNU LESSER GENERAL PUBLIC LICENSE Version 3, 29 June 2007",
        end: "authorization for you to choose that version for the Library",
        words: 1156,
        after: 0,
    },
    Long {
        id: "MPL-2.0",
        start: "Mozilla Public License Version 2.0",
        end: "Incompatible With Secondary Licenses, as defined by the Mozilla Public License",
        words: 2270,
        after: 1,
    },
    Long {
        id: "CC0-1.0",
        start: "CC0 1.0 Universal",
        end: "has no duty or obligation with respect to this CC0 or use of the Work",
        words: 1026,
        after: 0,
    },
];

/// What some add to Apache 2.0, that SPDX has a name for: a right more, whole too.
const EXCEPTIONS: [(&str, &str); 2] = [
    (
        "Swift-exception",
        "As an exception, if you use this Software to compile your source code and portions of this Software are embedded into the binary product as a result, you may redistribute such product without providing attribution as would otherwise be required by Sections 4(a), 4(b) and 4(d) of the License.",
    ),
    (
        "LLVM-exception",
        "As an exception, if, as a result of your compiling your source code, portions of this Software are embedded into an Object form of such source code, you may redistribute such embedded portions in such Object form without complying with the conditions of Sections 4(a), 4(b) and 4(d) of the License. In addition, if you combine or link compiled forms of this Software with software that is licensed under the GPLv2 (Combined Software) and if a court of competent jurisdiction determines that the patent provision (Section 3), the indemnity provision (Section 9) or other Section of the License conflicts with the conditions of the GPLv2, you may retroactively and prospectively choose to deem waived or otherwise exclude such Section(s) of the License, but only in their entirety and only with respect to the Combined Software.",
    ),
];

/// The words of a text, each with its line: in lower case, without punctuation. A lone
/// letter or digit is none: the number of a clause, an article, the `c` of a copyright.
fn words(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let mut word = String::new();
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            // The point of `2.0`, not that of `2.`.
            let within = c == '.'
                && word.ends_with(|c: char| c.is_ascii_digit())
                && chars.peek().is_some_and(char::is_ascii_digit);
            if c.is_alphanumeric() || within {
                word.extend(c.to_lowercase());
            } else {
                out.push((n, std::mem::take(&mut word)));
                if c == '…' {
                    out.push((n, "…".into()));
                }
            }
        }
        out.push((n, word));
    }
    out.retain(|(_, word)| word == "…" || word.chars().nth(1).is_some());
    out
}

/// A text being read: its words, and those already known as a part of a licence.
struct Reading {
    words: Vec<(usize, String)>,
    known: Vec<bool>,
}

impl Reading {
    fn holds(&self, at: usize, part: &[(usize, String)]) -> bool {
        self.words.len() >= at + part.len()
            && part
                .iter()
                .enumerate()
                .all(|(i, (_, word))| !self.known[at + i] && self.words[at + i].1 == *word)
    }

    /// The first place of `part` from `from`, at most `within` words further.
    fn find(&self, part: &[(usize, String)], from: usize, within: usize) -> Option<usize> {
        let last = self.words.len().checked_sub(part.len())?;
        (from..=last.min(from.saturating_add(within))).find(|&at| self.holds(at, part))
    }

    /// Where a short licence is, whole.
    fn short(&self, licence: &str) -> Option<(usize, usize)> {
        let licence = words(licence);
        let parts: Vec<_> = licence.split(|(_, word)| word == "…").collect();
        let mut from = 0;
        while let Some(start) = self.find(parts[0], from, usize::MAX) {
            let end = parts[1..]
                .iter()
                .try_fold(start + parts[0].len(), |at, part| {
                    self.find(part, at, NAMED).map(|found| found + part.len())
                });
            if let Some(end) = end {
                return Some((start, end));
            }
            from = start + 1;
        }
        None
    }

    fn long(&self, licence: &Long) -> Option<(usize, usize)> {
        let start = self.find(&words(licence.start), 0, usize::MAX)?;
        let end = words(licence.end);
        let at = self.find(&end, start, usize::MAX)?;
        // The address of a foundation, or of a link, changed over the years.
        if (at - start).abs_diff(licence.words) > licence.words / 100 {
            return None;
        }
        let end = at + end.len();
        let rest = self.words.len() - end;
        if rest <= licence.after {
            return Some((start, self.words.len()));
        }
        // Another licence follows: how to apply this one ends with its notice, a short one.
        let applied = self.find(&words(APPLIED), end, licence.after);
        Some((start, applied.map_or(end, |at| at + words(APPLIED).len())))
    }
}

/// The licences a text holds, as an SPDX expression (`MIT AND Apache-2.0` when it holds
/// both); none when it is not theirs only.
pub(crate) fn licence(text: &str) -> Option<String> {
    let words = words(text);
    let mut reading = Reading {
        known: vec![false; words.len()],
        words,
    };
    let mut found: Vec<&str> = Vec::new();
    let place = |found: &mut Vec<&str>,
                 reading: &mut Reading,
                 id: &'static str,
                 (start, end): (usize, usize)| {
        reading.known[start..end].fill(true);
        if !found.contains(&id) {
            found.push(id);
        }
    };
    // First: the end of the licence would hold it otherwise, and it would not be told.
    let mut exception = None;
    for (id, words) in EXCEPTIONS {
        if let Some((start, end)) = reading.short(words) {
            reading.known[start..end].fill(true);
            exception = Some(id);
        }
    }
    for licence in &LONG {
        while let Some(at) = reading.long(licence) {
            place(&mut found, &mut reading, licence.id, at);
        }
    }
    for (id, licence) in SHORT {
        while let Some(at) = reading.short(licence) {
            place(&mut found, &mut reading, id, at);
        }
    }
    if found.is_empty() {
        return None;
    }
    // What is beside it, line by line: a line that says who holds the copyright is not
    // counted, unless it says much more (a whole text may be on one line).
    let mut beside = vec![0; text.lines().count()];
    for ((line, _), known) in reading.words.iter().zip(&reading.known) {
        beside[*line] += usize::from(!known);
    }
    let beside: usize = text
        .lines()
        .zip(beside)
        .filter(|(line, words)| {
            let line = line.to_lowercase();
            let of_copyright = ["copyright", "(c)", "©", "all rights reserved"]
                .iter()
                .any(|mark| line.contains(mark));
            !of_copyright || *words > HOLDERS
        })
        .map(|(_, words)| words)
        .sum();
    // Of another licence, it is not known what it means.
    let of_apache = found.contains(&"Apache-2.0");
    (beside <= BESIDE && (exception.is_none() || of_apache)).then(|| {
        let all: Vec<String> = (found.iter())
            .map(|id| match exception {
                Some(with) if *id == "Apache-2.0" => format!("{id} WITH {with}"),
                _ => (*id).to_owned(),
            })
            .collect();
        all.join(" AND ")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const APACHE: &str = include_str!("../tests/licences/Apache-2.0.txt");
    const MPL: &str = include_str!("../tests/licences/MPL-2.0.txt");

    /// A short licence of the table, as a package holds it.
    fn short(id: &str) -> String {
        let (_, text) = SHORT.iter().find(|(i, _)| *i == id).unwrap();
        format!(
            "The {id} License\n\nCopyright (c) 2024-2026 Somebody and the others <me@example.com>\n\n{}\n",
            text.replace('…', "the name of Any Body, Inc. or its contributors")
        )
    }

    #[test]
    fn an_exception_is_told_with_its_licence() {
        // Without its appendix, as well as with it.
        let (terms, _) = APACHE.split_once("APPENDIX").unwrap();
        for apache in [APACHE, terms] {
            for (id, text) in EXCEPTIONS {
                let whole =
                    format!("{apache}\n\n## Exception to the Apache 2.0 License: ##\n\n{text}\n");
                let told = format!("Apache-2.0 WITH {id}");
                assert_eq!(licence(&whole).as_deref(), Some(&*told));
                // A word less, and it is another one.
                let other = whole.replace("and 4(d) of the License", "of the License");
                assert_ne!(licence(&other).as_deref(), Some(&*told));
                assert_eq!(licence(&format!("{}\n{text}", short("MIT"))), None);
            }
        }
    }

    #[test]
    fn a_licence_is_known_by_its_text() {
        for (id, _) in SHORT {
            // `Apache-2.0` too, by its notice.
            assert_eq!(licence(&short(id)).as_deref(), Some(id));
        }
        // Whatever its case, its lines, its marks.
        let mit = short("MIT");
        let other = mit
            .to_uppercase()
            .replace(". ", ".\n * ")
            .replace(", ", " ,\t");
        assert_eq!(licence(&other).as_deref(), Some("MIT"));
        assert_eq!(licence(APACHE).as_deref(), Some("Apache-2.0"));
        assert_eq!(licence(MPL).as_deref(), Some("MPL-2.0"));
        // Without how to apply it, as some do.
        let (terms, _) = APACHE.split_once("END OF TERMS AND CONDITIONS").unwrap();
        assert_eq!(licence(terms).as_deref(), Some("Apache-2.0"));
    }

    #[test]
    fn a_text_that_holds_several_licences_is_under_all_of_them() {
        let both = format!("{APACHE}\n-------\n\n{}", short("BSD-3-Clause"));
        assert_eq!(
            licence(&both).as_deref(),
            Some("Apache-2.0 AND BSD-3-Clause")
        );
        let twice = format!("{}\n{}", short("MIT"), short("MIT"));
        assert_eq!(licence(&twice).as_deref(), Some("MIT"));
    }

    #[test]
    fn a_licence_with_something_added_or_changed_is_not_that_licence() {
        let mit = short("MIT");
        let clause = "The grant of rights under the License will not include, and the License does not grant to you, the right to Sell the Software.";
        for changed in [
            // Before, after, in it; and beside a word of copyright.
            format!("{clause}\n{mit}"),
            format!("{mit}\n{clause}"),
            mit.replace("following conditions:", &format!("following conditions: {clause}")),
            format!("{mit}\nCopyright: {clause} {clause}"),
            mit.replace("and/or sell copies", "but not sell copies"),
            mit.replace("WITHOUT WARRANTY", "WITH WARRANTY"),
            // The LLVM exceptions, the advertising clause of the first BSD licence.
            format!("{APACHE}\n---- LLVM Exceptions to the Apache 2.0 License ----\n\nAs an exception, if, as a result of your compiling your source code, portions of this Software are embedded into an Object form of such source code, you may redistribute such embedded portions in such Object form without complying with the conditions."),
            short("BSD-3-Clause").replace("Neither the", "All advertising materials mentioning features or use of this software must display the following acknowledgement. Neither the"),
            "MIT".to_owned(),
            String::new(),
            // A whole text on one line, as PyPI may give it.
            format!("{mit} {clause} {clause}").replace('\n', " "),
        ] {
            assert_eq!(licence(&changed), None, "{changed}");
        }
        assert_eq!(licence(&mit.replace('\n', " ")).as_deref(), Some("MIT"));
    }
}
