# X-flake-axe-fade decisions

- **`expectNoA11yViolations` first waits until nothing on the page is fading or moving** (runner). A dialog takes the focus while it still fades in. A check that ran then read half-transparent text and reported a contrast fault that nobody sees. The wait is in `web/e2e/a11y.ts`, so no test that uses it has to remember. Three specs run axe by themselves and don't wait: `routes.test.ts`, `axe.fixture.test.ts` and `ui-checks/fixture-screens.fixture.test.ts`.
- **It hides no fault:** axe reads the finished page, the one people read. A test holds that text with too little contrast still fails after its fade.
- **What never ends isn't waited for,** such as a spinner, nor what follows the scroll. Anything else has 10 s; after that the test fails and names the animation and its element.
- **Tests only.** The app doesn't change.
