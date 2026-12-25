# X-guard-mcp-tools decisions

The merge guard (`.claude/hooks/merge-guard.sh`) judges the tools of a GitHub MCP server by the rules it has for commands. Repository tooling, not the product.

- **It sees every tool of a server whose name contains "github",** and the tools that write to a repository whatever their server is called. A tool of another server is judged only when its input names an owner and a repository.
- **Three groups:**
  - **Reads, and what a session does with its own pull request,** go through.
  - **Judged by their input:** files and branches (a release line for nobody, `main` or no branch only for the runner), comments and reviews (an operator instruction only from the runner), merges and auto-merge (only the runner).
  - **Any other tool is refused for every session.** The message names the tool and says to use `gh api`. A tool that sessions need is added to a group by name.
- **Commands too:** `git subtree push` is judged like a push. `git send-pack` is refused. Through the API, bringing a branch up to date with its upstream is judged as a write to that branch, and deployments and repository dispatches are refused for every session.
- **Without `jq` or Python** the guard refuses what it couldn't judge; everything else goes on.
