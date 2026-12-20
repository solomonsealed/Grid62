<?xml version="1.0" encoding="UTF-8"?>
<qgis version="3.34.0" styleCategories="Symbology">
  <!-- Seven exact differences in the synthetic survey. NaN stays transparent. -->
  <pipe>
    <rasterrenderer type="singlebandpseudocolor" band="1" opacity="1" alphaBand="-1"
                    classificationMin="-2" classificationMax="2">
      <rastershader>
        <colorrampshader colorRampType="EXACT" minimumValue="-2" maximumValue="2" clip="1">
          <item value="-2" color="#ffaf77" alpha="255" label="-2 m"/>
          <item value="-1" color="#ee7355" alpha="255" label="-1 m"/>
          <item value="-0.5" color="#94453e" alpha="255" label="-0.5 m"/>
          <item value="0" color="#20303c" alpha="255" label="0 m (unchanged)"/>
          <item value="0.5" color="#12616b" alpha="255" label="+0.5 m"/>
          <item value="1" color="#0eaaa5" alpha="255" label="+1 m"/>
          <item value="2" color="#6bf3d3" alpha="255" label="+2 m"/>
        </colorrampshader>
      </rastershader>
    </rasterrenderer>
  </pipe>
</qgis>
