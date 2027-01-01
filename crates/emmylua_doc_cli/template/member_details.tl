{% macro details(member) -%}
{% if member.overloads %}
**Overloads**

{% for o in member.overloads %}{{ o }}
{% endfor %}
{% endif %}
{% if member.return_overloads %}
**Return variants**

{% for row in member.return_overloads %}- {% for r in row %}{% if not loop.first %}, {% endif %}{% if r.name %}**{{ r.name }}** {% endif %}{% if r.type_text %}(*{{ r.type_text }}*){% endif %}{% if r.description %} - {{ r.description }}{% endif %}{% endfor %}
{% endfor %}
{% endif %}
{% if member.params %}
**Parameters**

{% for p in member.params %}- **{{ p.name }}**{% if p.type_text %} (*{{ p.type_text }}*){% endif %}{% if p.description %} - {{ p.description }}{% endif %}
{% endfor %}
{% endif %}
{% if member.returns %}
**Returns**

{% for r in member.returns %}- {% if r.name %}**{{ r.name }}** {% endif %}{% if r.type_text %}(*{{ r.type_text }}*){% endif %}{% if r.description %} - {{ r.description }}{% endif %}
{% endfor %}
{% endif %}
{% if member.raises %}
**Raises**

{% for r in member.raises %}- {% if r.type_text %}(*{{ r.type_text }}*){% endif %}{% if r.description %} - {{ r.description }}{% endif %}
{% endfor %}
{% endif %}
{%- endmacro details %}
