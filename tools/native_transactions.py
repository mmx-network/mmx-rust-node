"""Extract the signed transaction path from either supported C++ node layout."""


def transaction_reference(template, source):
    start = source.index('void Node::execute(\tstd::shared_ptr<const Transaction>')
    prefix = 'template<bool Preview>\n'
    if source[:start].endswith(prefix):
        start -= len(prefix)
        template = template.replace(
            '    void execute(',
            '    template<bool Preview> std::shared_ptr<const exec_result_t> evaluate('
            'std::shared_ptr<const Transaction>, std::shared_ptr<const execution_context_t>) const;\n'
            '    template<bool Preview> void execute(', 1)
    end = source.index('\nvoid Node::validate_diff_adjust', start)
    methods = source[start:end].replace('Node::', 'ReferenceNode::')
    return template.replace('// MMX_NATIVE_VALIDATION', methods)
