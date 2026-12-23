{% macro to_csv() %}
COPY {{ this }} TO '{{ env_var("OUT") }}/{{ this.name }}.csv' (HEADER)
{% endmacro %}
