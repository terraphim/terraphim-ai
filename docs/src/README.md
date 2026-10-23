# Terraphim documentation

This folder is a source for Terraphim documentation as well as demonstration for Terraphim Engineer role:

synonyms:: terraphim documentation, readme
checklist:: readme


[kg](./kg) folder is an example of personal knowledge graph used for testing, fixtures, and domain-specific terminology including bug reporting and issue tracking

Example configuration for this KG:

```
"Terraphim Engineer": {
  "shortname": "terraphim-engineer",
  "name": "Terraphim Engineer",
  "relevance_function": "terraphim-graph",
  "theme": "superhero",
  "kg": {
    "automata_path": {
      "Local": "data/term_to_id_test.json"
    },
    "knowledge_graph_local": {
      "input_type": "markdown",
      "path": "/Users/alex/projects/terraphim/terraphim-ai/docs/src/kg",
      "public": true,
      "publish": true
    }
  },
  "haystacks": [
    {
      "path": "/Users/alex/projects/terraphim/terraphim-ai/docs/src/",
      "service": "Ripgrep"
    }
  ]
},
```

- [ ]

- to do list
- todo list

- [ ] My todo

- \[ \]
