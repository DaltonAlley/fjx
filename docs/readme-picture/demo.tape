# fjx README picture: a real recording of the current build.
# It runs read-only commands and one dry run against the fjx repository,
# so it needs a fjx login for that host. Re-record from the repo root:
#   cargo build --locked --release
#   nix shell nixpkgs#vhs -c vhs docs/readme-picture/demo.tape

Output docs/images/fjx-demo.gif

Set Shell bash
Set FontSize 16
Set Width 1440
Set Height 400
Set Padding 20
Set TypingSpeed 40ms
Set Theme "Builtin Dark"

Hide
Type "export PATH=$PWD/target/release:$PATH PS1='$ ' && clear"
Enter
Show

Type "fjx pr list --state all --limit 3"
Sleep 400ms
Enter
Sleep 2.5s

Type "fjx pr checks 49"
Sleep 400ms
Enter
Sleep 3s

Type "fjx issue list --state all --limit 2 --json --fields number,title"
Sleep 400ms
Enter
Sleep 3s

Type `fjx issue create --title "Fix a typo" --body "See line 3." --dry-run`
Sleep 400ms
Enter
Sleep 4s
