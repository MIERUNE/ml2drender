export function watch(initial, commit) {
    const values = $state(initial);
    const release = $effect.root(() => {
        $effect(() => {
            // Capture only the small dynamic subtree, while reading proxy dependencies.
            commit($state.snapshot(values));
        });
    });
    return {values, release};
}
