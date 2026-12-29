<script>
  let { count = $bindable(), selected } = $props();
</script>

<label>Places
  <select bind:value={count}>
    <option value={0}>Hidden</option>
    <option value={300}>300 points</option>
    <option value={50000}>50,000 points</option>
  </select>
</label>
<span class="selection">{selected == null ? 'Click a place to inspect' : 'Place #' + selected}</span>
