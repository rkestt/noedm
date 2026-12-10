<script lang="ts">
  import type { Provenance } from "./api";
  import { provenanceLabel, provenanceDot, provenanceTip } from "./view";

  let {
    prov,
    id,
    compact = false,
  }: { prov: Provenance; id: string; compact?: boolean } = $props();
</script>

<span class="prov-wrap">
  <button
    type="button"
    class="prov {provenanceDot[prov]}"
    aria-label={`Provenance: ${provenanceLabel[prov]}`}
    aria-describedby={`${id}-tip`}
  ></button>
  <span class="prov-pop" id={`${id}-tip`} role="tooltip">{provenanceTip[prov]}</span>
  {#if !compact}
    <span class="prov-cap">{provenanceLabel[prov]}</span>
  {/if}
</span>
