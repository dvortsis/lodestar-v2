# Acceptance

Do this with real data, and also with none, with one, with thousands, and with very long names.

**Skins**
- [ ] All five skins, each in light and dark, on every page. Plus two of the 30 palettes in a skin that is not theirs
- [ ] The three bars are all light in light palettes, and the logo can be read on them
- [ ] A change of skin keeps the page, the scroll position, the selection and typed text
- [ ] A reload keeps the choice, without a flash of other colors
- [ ] `grep` finds no color outside the token files and no skin id in a component

**Layout**
- [ ] 320, 390, 768, 1440 × 800 and 2250 px, with the details panel open and closed: no sideways scrolling, nothing cut off or on top of something else
- [ ] Text size 125 % and density Spacious on the fullest page
- [ ] Numbers line up. Nothing moves while something loads or counts
- [ ] Rows of entities have the name on a line of its own and the rest on one bottom line, also right after Start and Stop

**Use**
- [ ] The main task of each page can be done without a mouse, and the focus can always be seen
- [ ] Ctrl+K, `/`, `?`, Alt+number and Esc work on every page
- [ ] Each row and card has a right-click menu with the same actions as its buttons
- [ ] Each control that is off says why
- [ ] The words for taking away are those of `wording.md`, and "Discard" is nowhere
- [ ] What can be dragged can also be moved with the keyboard and with a finger, and Esc cancels a drag
- [ ] Each action is undone, reversed or asked about, as in `behavior.md`
- [ ] The focus returns after each dialog, menu and removal

**States**
- [ ] Loading, slow, empty, no match, error, error while old data is shown, and offline: seen on each page that reads something
- [ ] No number, percent or state that the app does not really know

**Access**
- [ ] `npm run contrast` in this kit passes after any change of a color, and an automatic check such as axe finds nothing on each page, in one light and one dark skin
- [ ] Reduced motion and forced colors (Windows high contrast) work

**Speed**
- [ ] A click shows something within 100 ms, also in the longest list and with everything running

**Left over**
- [ ] Nothing of the sample is left: "Your App", its logos, its sections, its data
- [ ] Unused parts of the kit's CSS may stay. Removing them is not worth the risk before the app is finished

Report what you checked, what you added to the kit, and what is still open.
