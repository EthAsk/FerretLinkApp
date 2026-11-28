# Contributing

Thanks for helping improve FerretLink. Bug reports and suggested changes are
welcome.

## Suggesting a feature

You don't need to write code to suggest something. Open an issue and describe
what you're trying to do, who it's for and how you manage today. Please check
the [roadmap](https://ferretlink.com/roadmap.html) first. Requests are
weighed against how many people need them and how well they fit, and we can't
promise dates. Pull requests are welcome but optional; for anything sizeable,
please agree the idea in an issue first so you don't spend time on something we
won't merge.

## Pull requests

Every pull request is reviewed by Ethan Askew T/A Ferret Link, who decides
whether to accept it; nothing is merged without that review.

Accepted changes are added to our own development copy and appear here in the
next release, so your pull request may be closed once its change is included
rather than merged directly.

## Licence for your contribution — please read

This project is source-available under the Elastic License 2.0 and is also sold
under paid licences. To keep that possible, every contribution must be made on
these terms:

> By submitting a contribution (code, documentation or other material) to this
> repository, you:
>
> 1. confirm that you wrote it, or otherwise have the right to submit it, and
>    that it does not knowingly infringe anyone else's rights;
> 2. grant Ethan Askew T/A Ferret Link a perpetual, worldwide, non-exclusive,
>    royalty-free, irrevocable licence to use, copy, modify, distribute,
>    sublicense and relicense your contribution, under any terms, including the
>    Elastic License 2.0 and commercial licences; and
> 3. understand that your contribution is provided "as is", without warranty,
>    and that you keep the copyright in it.

To confirm, add a `Signed-off-by` line to each commit (`git commit -s`), using
your real name and email. Pull requests without sign-off cannot be merged.

## Ground rules

- Do not include secrets, credentials, device IDs or real customer data in
  issues, commits, logs or screenshots.
- Security issues go through [SECURITY.md](SECURITY.md), never public issues.
- Pull requests that remove, weaken or bypass licence checks, consent prompts
  or the audit log will not be accepted.
- Before opening a pull request, run `cargo test`, `cargo clippy --all-targets
  -- -D warnings`, `cargo audit` and `cargo deny check`.
