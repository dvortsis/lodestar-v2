# X-auth-ended-session decisions

- **What failed:** when the session had ended by the time someone confirmed the Legal Notice at sign-in, they saw "Something went wrong on the server", and trying again gave the same. Only a reload got them to sign-in.
- **Cause:** a request refused for want of a session normally goes to sign-in by itself. The sign-in page's own requests are left out of that, so a wrong password doesn't send the page to itself, and confirming the notice is one of them. The page didn't know the answer and took it for a server error.
- **Fix:** the page shows the sign-in form in the notice's place, with the focus on the password. After signing in, the notice comes back with its box clear, because it was never recorded. Then the visitor goes on to the page they wanted: the address keeps it throughout.
- **An instance that needs its first-run setup again** goes to `/setup`, as everywhere else.
- **No new words.** The form appears without a reason, as it does whenever a session ends. The Legal Notice's text doesn't change.
- **The other steps:**
  - `/setup` has no such gap: none of its requests needs a session, and a setup finished elsewhere already goes to sign-in.
  - `/welcome` goes to sign-in at the next request after the session ends. But its first check passed over a pending notice and showed the wizard until a request was refused. It now goes to the notice at once and comes back after it.
- **After the review (X-auth-ended-session-b):**
  - The notice is loaded again after signing back in, so a new version is confirmed once, not twice.
  - Nothing says "Something went wrong on the server" on the way to `/setup` any more.
