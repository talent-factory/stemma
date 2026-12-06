//! The messages of the requests of a namespace that are no statements (ADR-030, decisions 8, 11
//! and 12): the creation of a repository and its answer, the list of the repositories, and the
//! list of the owner overrides.
//!
//! The creation of a repository, `POST <hub>/<namespace>/api/repositories`, carries a token and
//! no signature ([`NewRepository`]), and is answered with the ID that the hub assigned before
//! the first push ([`CreatedRepository`]):
//!
//! ```text
//! stemma-protocol 1                     stemma-protocol 1
//! name <repository>                     repository <ID>
//! visibility public|private
//! ```
//!
//! The list of the repositories, the answer to `GET <hub>/<namespace>/api/repositories`, names
//! the repositories that the sender may read, sorted by their names, each followed directly by
//! the reason of its freeze if it is frozen ([`RepositoryList`]). An empty list is the first line
//! alone:
//!
//! ```text
//! stemma-protocol 1
//! repository <name> <ID> public|private     zero or more, in the order of the names
//! frozen <reason>                           directly after a frozen repository
//! ```
//!
//! The list of the owner overrides, the answer to `GET <hub>/<namespace>/api/overrides`, is no
//! new format: the held statements of the kind owner-override, one after another, sorted by
//! the ID of their repository and then by their number ([`OverrideList`]). The repository ID of
//! each entry is the `repository` line of its statement. An empty list is an empty body, as for
//! a range of held statements.

use std::collections::BTreeSet;
use std::fmt;

use super::{parse_new_name, parse_repository, problem, Name, NamespaceProblem};
use crate::protocol::held::{read_held, HeldParseError, HeldStatement};
use crate::protocol::statement::StatementKind;
use crate::protocol::VERSION;
use crate::protocol::{first_line, malformed, Lines, Malformed, ParseError, Reason, RepositoryId};

/// Whether a repository is public or private on its hub (ADR-027).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Visibility {
    /// Everyone may read the repository, also without a token.
    Public,
    /// Only who holds a right may read the repository.
    Private,
}

impl Visibility {
    /// Both, in the order of this type.
    pub const ALL: [Self; 2] = [Self::Public, Self::Private];

    /// The word of the visibility in its line.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Private => "private",
        }
    }

    fn parse(line: usize, text: &str) -> Result<Self, ParseError> {
        Self::ALL
            .into_iter()
            .find(|visibility| visibility.name() == text)
            .ok_or(problem(line, NamespaceProblem::Visibility))
    }
}

impl fmt::Display for Visibility {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The request to create a repository in a namespace (ADR-030, decision 8): its name and its
/// visibility. It carries no signature; the token names the account.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NewRepository {
    name: Name,
    visibility: Visibility,
}

impl NewRepository {
    /// The request.
    ///
    /// # Errors
    ///
    /// [`NamespaceProblem::Reserved`] if the name is reserved.
    pub fn try_new(name: Name, visibility: Visibility) -> Result<Self, NamespaceProblem> {
        if name.is_reserved() {
            return Err(NamespaceProblem::Reserved);
        }
        Ok(Self { name, visibility })
    }

    /// The name of the new repository.
    pub fn name(&self) -> &Name {
        &self.name
    }

    /// Its visibility.
    pub fn visibility(&self) -> Visibility {
        self.visibility
    }

    /// Writes the request.
    pub fn encode(&self) -> Vec<u8> {
        format!(
            "{}name {}\nvisibility {}\n",
            first_line(VERSION),
            self.name,
            self.visibility
        )
        .into_bytes()
    }

    /// Reads the request, as [`encode`](Self::encode) writes it, and nothing else.
    ///
    /// # Errors
    ///
    /// Returns an error for input that is not UTF-8, a first line that is missing or malformed,
    /// another protocol version, a line that is missing, unknown, or repeated, a name that breaks
    /// the rule of names or is reserved, and a visibility that is not `public` or `private`. The
    /// hub answers all of them with `malformed` and 400.
    pub fn parse(bytes: &[u8]) -> Result<Self, ParseError> {
        let mut lines = Lines::open(bytes)?;
        let (line, value) = lines.require("name")?;
        let name = parse_new_name(line, value)?;
        let (line, value) = lines.require("visibility")?;
        let visibility = Visibility::parse(line, value)?;
        lines.end()?;
        Ok(Self { name, visibility })
    }
}

/// The answer to the creation of a repository (ADR-030, decision 8): the ID that the hub assigned
/// to it before its first push. A repetition of the same request by the same account, before the
/// repository has a `main`, is answered with the same ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CreatedRepository {
    id: RepositoryId,
}

impl CreatedRepository {
    /// The answer for the repository `id`.
    pub fn new(id: RepositoryId) -> Self {
        Self { id }
    }

    /// The ID of the repository.
    pub fn id(&self) -> RepositoryId {
        self.id
    }

    /// Writes the answer.
    pub fn encode(&self) -> Vec<u8> {
        format!("{}repository {}\n", first_line(VERSION), self.id).into_bytes()
    }

    /// Reads the answer, as [`encode`](Self::encode) writes it, and nothing else.
    ///
    /// # Errors
    ///
    /// Returns an error for input that is not UTF-8, a first line that is missing or malformed,
    /// another protocol version, a line that is missing, unknown, or repeated, and an ID that is
    /// not in canonical form.
    pub fn parse(bytes: &[u8]) -> Result<Self, ParseError> {
        let mut lines = Lines::open(bytes)?;
        let (line, value) = lines.require("repository")?;
        let id = parse_repository(line, value)?;
        lines.end()?;
        Ok(Self { id })
    }
}

/// One repository of the list of a namespace ([`RepositoryList`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedRepository {
    name: Name,
    id: RepositoryId,
    visibility: Visibility,
    frozen: Option<Reason>,
}

impl ListedRepository {
    /// The entry of the repository `id` with its current name, its visibility, and the reason of
    /// its freeze if it is frozen.
    ///
    /// # Errors
    ///
    /// [`NamespaceProblem::Reserved`] if the name is reserved: the namespace repository is not
    /// listed.
    pub fn try_new(
        name: Name,
        id: RepositoryId,
        visibility: Visibility,
        frozen: Option<Reason>,
    ) -> Result<Self, NamespaceProblem> {
        if name.is_reserved() {
            return Err(NamespaceProblem::Reserved);
        }
        Ok(Self {
            name,
            id,
            visibility,
            frozen,
        })
    }

    /// The current name of the repository.
    pub fn name(&self) -> &Name {
        &self.name
    }

    /// The ID of the repository.
    pub fn id(&self) -> RepositoryId {
        self.id
    }

    /// Its visibility.
    pub fn visibility(&self) -> Visibility {
        self.visibility
    }

    /// The reason of its freeze, if it is frozen.
    pub fn frozen(&self) -> Option<&Reason> {
        self.frozen.as_ref()
    }
}

/// The repositories of a namespace that the sender may read (ADR-030, decision 11), in the order
/// of their names, each name once. Deleted repositories, old names, and the namespace repository
/// are not listed. An empty list is valid.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepositoryList(Vec<ListedRepository>);

impl RepositoryList {
    /// The list of `repositories`. They are sorted by their names, so the order of the argument
    /// does not matter.
    ///
    /// # Errors
    ///
    /// [`NamespaceProblem::Repeated`] if a name or an ID is listed twice: a repository stands
    /// once, under its current name.
    pub fn try_new(mut repositories: Vec<ListedRepository>) -> Result<Self, NamespaceProblem> {
        repositories.sort_by(|a, b| a.name.cmp(&b.name));
        let mut ids = BTreeSet::new();
        if repositories
            .windows(2)
            .any(|pair| pair[0].name == pair[1].name)
            || !repositories.iter().all(|listed| ids.insert(listed.id))
        {
            return Err(NamespaceProblem::Repeated);
        }
        Ok(Self(repositories))
    }

    /// The repositories, in the order of their names.
    pub fn repositories(&self) -> &[ListedRepository] {
        &self.0
    }

    /// Writes the list.
    pub fn encode(&self) -> Vec<u8> {
        let mut text = first_line(VERSION);
        for repository in &self.0 {
            text.push_str(&format!(
                "repository {} {} {}\n",
                repository.name, repository.id, repository.visibility
            ));
            if let Some(reason) = &repository.frozen {
                text.push_str(&format!("frozen {reason}\n"));
            }
        }
        text.into_bytes()
    }

    /// Reads the list, as [`encode`](Self::encode) writes it, and nothing else.
    ///
    /// # Errors
    ///
    /// Returns an error for input that is not UTF-8, a first line that is missing or malformed,
    /// another protocol version, a `repository` line without its three fields, a name that
    /// breaks the rule of names or is reserved, an ID that is not in canonical form, a visibility
    /// that is not `public` or `private`, a name that does not come after the one before it,
    /// which includes a name that stands twice ([`Malformed::Order`]), an ID that stands twice
    /// ([`NamespaceProblem::Repeated`]), a reason of a freeze that
    /// is empty or holds a control character or a line separator ([`Malformed::Reason`]), and a
    /// `frozen` line that does not follow a `repository` line directly or follows a second time.
    pub fn parse(bytes: &[u8]) -> Result<Self, ParseError> {
        let mut lines = Lines::open(bytes)?;
        let mut repositories: Vec<ListedRepository> = Vec::new();
        let mut ids = BTreeSet::new();
        while let Some((line, value)) = lines.take("repository")? {
            let fields: Vec<&str> = value.split(' ').collect();
            let [name, id, visibility] = fields[..] else {
                return Err(malformed(line, Malformed::Fields));
            };
            let name = parse_new_name(line, name)?;
            if repositories
                .last()
                .is_some_and(|before| before.name >= name)
            {
                return Err(malformed(line, Malformed::Order));
            }
            let id = parse_repository(line, id)?;
            if !ids.insert(id) {
                return Err(problem(line, NamespaceProblem::Repeated));
            }
            let visibility = Visibility::parse(line, visibility)?;
            let frozen = match lines.take("frozen")? {
                Some((line, reason)) => {
                    Some(Reason::try_new(reason).map_err(|_| malformed(line, Malformed::Reason))?)
                }
                None => None,
            };
            repositories.push(ListedRepository {
                name,
                id,
                visibility,
                frozen,
            });
        }
        lines.end()?;
        Ok(Self(repositories))
    }
}

/// The owner overrides of the readable repositories of a namespace (ADR-030, decision 12): held
/// statements of the kind owner-override, sorted by the ID of their repository and then by their
/// number, each once. No new format: the list is the held statements one after another, and the
/// ID of the repository of each is the one that its statement names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OverrideList(Vec<HeldStatement>);

/// The place of a held statement in the order of an [`OverrideList`], or why it has none.
fn place(held: &HeldStatement) -> Result<(RepositoryId, u64), NamespaceProblem> {
    let statement = held.statement();
    match (statement.kind(), statement.body().repository()) {
        (StatementKind::Override, Some(repository)) => Ok((repository, held.number())),
        _ => Err(NamespaceProblem::Override),
    }
}

impl OverrideList {
    /// The list of `overrides`. They are sorted by the ID of their repository and then by their
    /// number, so the order of the argument does not matter.
    ///
    /// # Errors
    ///
    /// [`NamespaceProblem::Override`] if a held statement is no owner override or names no
    /// repository, and [`NamespaceProblem::Repeated`] if one repository and number stand twice.
    pub fn try_new(overrides: Vec<HeldStatement>) -> Result<Self, NamespaceProblem> {
        let mut placed = overrides
            .into_iter()
            .map(|held| place(&held).map(|at| (at, held)))
            .collect::<Result<Vec<_>, _>>()?;
        placed.sort_by_key(|(at, _)| *at);
        if placed.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err(NamespaceProblem::Repeated);
        }
        Ok(Self(placed.into_iter().map(|(_, held)| held).collect()))
    }

    /// The overrides, in the order of their repositories and numbers.
    pub fn overrides(&self) -> &[HeldStatement] {
        &self.0
    }

    /// Writes the list: the held statements one after another.
    pub fn encode(&self) -> Vec<u8> {
        self.0.iter().flat_map(HeldStatement::encode).collect()
    }

    /// Reads the list, as [`encode`](Self::encode) writes it, and nothing else. An empty input
    /// is an empty list.
    ///
    /// # Errors
    ///
    /// [`HeldParseError`] with the position of the first held statement that
    /// [`read_held`] refuses, that is no owner override or names no repository
    /// ([`NamespaceProblem::Override`] on its first line), or that does not come after the one
    /// before it in the order of the list, which includes one that stands twice
    /// ([`Malformed::Order`] on its first line).
    pub fn parse(bytes: &[u8]) -> Result<Self, HeldParseError> {
        let held = read_held(bytes)?;
        let mut before: Option<(RepositoryId, u64)> = None;
        for (index, one) in held.iter().enumerate() {
            let refused = |error| HeldParseError {
                position: index + 1,
                error,
            };
            let at = place(one).map_err(|reason| refused(problem(1, reason)))?;
            if before.is_some_and(|before| before >= at) {
                return Err(refused(malformed(1, Malformed::Order)));
            }
            before = Some(at);
        }
        Ok(Self(held))
    }
}

#[cfg(test)]
pub(crate) mod tests;
